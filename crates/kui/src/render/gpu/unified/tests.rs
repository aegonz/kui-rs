use super::*;

const _: () = {
    assert!(UnifiedRenderer::INITIAL_VERTEX_CAPACITY > 0);
    assert!(UnifiedRenderer::INITIAL_INDEX_CAPACITY > 0);
};

#[test]
fn test_initial_capacities() {
    // Compile-time assertions above validate constants.
}

#[test]
fn snap_backdrop_blur_source_rect_aligns_fractional_origin_to_integers() {
    // Sub-pixel widget position: dest_rect at fractional pixels.
    // Padding is integer (the upstream `.ceil()` guarantees this).
    let viewport = Size::new(1000.0, 1000.0);
    let snapped = snap_backdrop_blur_source_rect([100.4, 50.7, 200.6, 150.3], 20.0, viewport);
    // All four corners must end up on integer pixel boundaries so the
    // GPU copy origin (which uses `source_rect[0].round()`) and the
    // composite UV math (which uses raw `source_rect[0]`) refer to the
    // same swapchain pixel.
    assert_eq!(snapped, [80.0, 30.0, 221.0, 171.0]);
    for &v in &snapped {
        assert!(
            (v - v.floor()).abs() < f32::EPSILON,
            "snapped source rect must be integer-aligned, got {v}"
        );
    }
}

#[test]
fn snap_backdrop_blur_source_rect_clamps_to_viewport_bounds() {
    // Viewport-edge case: dest extends near the right edge so padding
    // would overshoot. The snapped right edge must stay <= viewport.
    let viewport = Size::new(200.0, 100.0);
    let snapped = snap_backdrop_blur_source_rect([180.5, 70.5, 199.5, 99.5], 30.0, viewport);
    let [left, top, right, bottom] = snapped;
    assert!(left >= 0.0, "left clamped to viewport origin: {left}");
    assert!(top >= 0.0, "top clamped to viewport origin: {top}");
    assert!(
        right <= viewport.width,
        "right clamped to viewport width: {right} vs {}",
        viewport.width
    );
    assert!(
        bottom <= viewport.height,
        "bottom clamped to viewport height: {bottom} vs {}",
        viewport.height
    );
    for &v in &[left, top, right, bottom] {
        assert!(
            (v - v.floor()).abs() < f32::EPSILON,
            "snapped source rect must stay integer-aligned even at viewport edges, got {v}"
        );
    }
}

#[test]
fn snap_backdrop_blur_source_rect_already_integer_is_identity() {
    let viewport = Size::new(1000.0, 1000.0);
    let snapped = snap_backdrop_blur_source_rect([100.0, 50.0, 200.0, 150.0], 20.0, viewport);
    assert_eq!(snapped, [80.0, 30.0, 220.0, 170.0]);
}

#[test]
fn test_blur_group_origin_translation_stays_logical_before_tessellation_scale() {
    let translation = blur_group_origin_translation(100.0, 50.0);
    let primitive = Primitive::filled_rect(
        Rect::from_xywh(120.0, 80.0, 10.0, 10.0),
        crate::style::Color::WHITE,
    )
    .transformed(&translation);

    let Primitive::Rect(rect) = primitive else {
        panic!("expected rect");
    };

    // Post-ADR-003: `Primitive::transformed` composes the translation onto
    // the rect's per-primitive transform rather than baking it into bounds.
    // The world rect is still at (20, 30) — verified via world_bounds().
    let world = rect.world_bounds();
    assert_eq!(world.left(), 20.0);
    assert_eq!(world.top(), 30.0);
    assert_eq!(world.left() * 2.0, 40.0);
    assert_eq!(world.top() * 2.0, 60.0);
}

#[test]
fn test_frame_glyph_expands_monochrome_coverage_to_rgba() {
    let rasterized = RasterizedGlyph {
        data: vec![0, 127, 255],
        width: 3,
        height: 1,
        bearing_x: 0,
        bearing_y: 1,
        is_color: false,
    };

    assert_eq!(
        FrameGlyph::atlas_data(&rasterized),
        vec![255, 255, 255, 0, 255, 255, 255, 127, 255, 255, 255, 255]
    );
}

#[test]
fn test_frame_glyph_preserves_color_rgba_pixels() {
    let pixels = vec![10, 20, 30, 40, 50, 60, 70, 80];
    let rasterized = RasterizedGlyph {
        data: pixels.clone(),
        width: 2,
        height: 1,
        bearing_x: 0,
        bearing_y: 1,
        is_color: true,
    };

    assert_eq!(FrameGlyph::atlas_data(&rasterized), pixels);
}

#[test]
fn test_offscreen_texture_composites_use_premultiplied_alpha_blending() {
    let blend = premultiplied_alpha_blend();

    assert_eq!(blend, wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
    assert_eq!(blend.color.src_factor, wgpu::BlendFactor::One);
    assert_eq!(blend.color.dst_factor, wgpu::BlendFactor::OneMinusSrcAlpha);
}

#[test]
fn test_vector_supersample_bounds_include_edge_feather_padding() {
    let content_bounds = Rect::from_xywh(10.0, 20.0, 14.0, 14.0);

    let dest_bounds = vector_supersample_dest_bounds(
        content_bounds,
        crate::render::VectorSupersamplingPolicy::SMALL_SYMBOLS,
    );

    assert_eq!(dest_bounds, Rect::from_xywh(9.0, 19.0, 16.0, 16.0));
}

#[test]
fn test_low_density_text_origin_snaps_to_physical_pixels() {
    let policy = TextRasterizationPolicy::for_scale_factor(1.0);

    assert_eq!(policy.place_origin((10.25, 20.75)), (10.0, 21.0));
}

#[test]
fn test_low_density_snap_includes_fractional_scaled_modes() {
    let policy = TextRasterizationPolicy::for_scale_factor(1.25);

    assert_eq!(policy.place_origin((8.49, 9.51)), (8.0, 10.0));
}

#[test]
fn test_high_density_text_origin_preserves_fractional_position() {
    let policy = TextRasterizationPolicy::for_scale_factor(2.0);

    assert_eq!(policy.place_origin((10.25, 20.75)), (10.25, 20.75));
}

#[test]
fn test_invalid_density_text_origin_preserves_fractional_position() {
    let zero_policy = TextRasterizationPolicy::for_scale_factor(0.0);
    let infinite_policy = TextRasterizationPolicy::for_scale_factor(f32::INFINITY);

    assert_eq!(zero_policy.place_origin((10.25, 20.75)), (10.25, 20.75));
    assert_eq!(infinite_policy.place_origin((10.25, 20.75)), (10.25, 20.75));
}

#[test]
fn test_snap_position_matches_place_origin() {
    // `snap_position` is the geometry-vertex alias of `place_origin`.
    // Verify the two paths produce identical output across all density
    // tiers so callers can use whichever name fits the call site.
    for scale in [0.5, 1.0, 1.25, 1.5, 2.0, 3.0] {
        let policy = TextRasterizationPolicy::for_scale_factor(scale);
        for input in [(0.0, 0.0), (10.25, 20.75), (-3.49, 7.51)] {
            assert_eq!(
                policy.place_origin(input),
                policy.snap_position(input),
                "diverged at scale={scale}, input={input:?}"
            );
        }
    }
}

#[test]
fn test_shrink_if_idle_keeps_capacity_when_highwater_above_threshold() {
    let mut buffer: Vec<u32> = Vec::with_capacity(1024);
    buffer.resize(300, 0);

    // 300 / 1024 ≈ 29% — above the 25% (=256) threshold, so capacity stays.
    UnifiedRenderer::shrink_if_idle(&mut buffer, 300, 0);

    assert_eq!(buffer.capacity(), 1024);
}

#[test]
fn test_shrink_if_idle_shrinks_to_twice_highwater_when_idle() {
    let mut buffer: Vec<u32> = Vec::with_capacity(1024);
    // High-water is 100, well below the 256 threshold.
    UnifiedRenderer::shrink_if_idle(&mut buffer, 100, 0);

    // Capacity is 2 * highwater (Vec may round up but never exceed previous).
    assert!(buffer.capacity() >= 200);
    assert!(buffer.capacity() < 1024);
}

#[test]
fn test_shrink_if_idle_respects_floor_capacity() {
    let mut buffer: Vec<u32> = Vec::with_capacity(8192);
    UnifiedRenderer::shrink_if_idle(&mut buffer, 0, 1024);

    // Floor prevents reclaiming below the minimum so the next allocation
    // doesn't immediately re-grow.
    assert!(buffer.capacity() >= 1024);
    assert!(buffer.capacity() < 8192);
}

#[test]
fn test_shrink_if_idle_handles_empty_buffer() {
    let mut buffer: Vec<u32> = Vec::new();

    // Shouldn't panic on a zero-capacity buffer.
    UnifiedRenderer::shrink_if_idle(&mut buffer, 0, 0);

    assert_eq!(buffer.capacity(), 0);
}

#[test]
fn test_buffer_pool_selects_smallest_sufficient_capacity() {
    let capacities = [(0, 1024), (1, 8192), (2, 4096), (3, 2048)];

    assert_eq!(
        UnifiedRenderer::best_capacity_index(capacities, 2000),
        Some(3)
    );
}

#[test]
fn test_buffer_pool_rejects_too_small_capacities() {
    let capacities = [(0, 1024), (1, 2048), (2, 4096)];

    assert_eq!(UnifiedRenderer::best_capacity_index(capacities, 8192), None);
}

#[test]
fn test_rounded_rect_key_quantizes_to_half_pixels() {
    let key = support::RoundedRectKey::new(10.24, 20.26, [1.24, 1.26, 2.0, 2.24]);

    assert_eq!(key.width(), 10.0);
    assert_eq!(key.height(), 20.5);
    assert_eq!(key.radii(), [1.0, 1.5, 2.0, 2.0]);
}

#[test]
fn test_rounded_rect_perimeter_uses_cached_relative_points() {
    let key = support::RoundedRectKey::new(100.0, 50.0, [10.0, 10.0, 10.0, 10.0]);
    let points = UnifiedRenderer::build_rounded_rect_perimeter(key);

    assert!(!points.is_empty());
    let first = points
        .first()
        .expect("perimeter should contain corner points");
    assert!(first[0].abs() < f32::EPSILON);
    assert!((first[1] - 10.0).abs() < 0.001);
    assert!(
        points
            .iter()
            .all(|point| point[0] >= 0.0 && point[0] <= 100.0)
    );
    assert!(
        points
            .iter()
            .all(|point| point[1] >= 0.0 && point[1] <= 50.0)
    );
}

#[test]
fn test_scissor_from_no_clip() {
    let viewport = Size::new(800.0, 600.0);
    assert_eq!(
        ScissorRect::from_clip(UnifiedVertex::NO_CLIP, viewport),
        ClipScissor::Unclipped
    );
}

#[test]
fn test_scissor_from_clip_intersects_viewport() {
    let viewport = Size::new(800.0, 600.0);
    let scissor = ScissorRect::from_clip([-10.5, 20.25, 1000.0, 90.5], viewport);

    assert_eq!(
        scissor,
        ClipScissor::Clipped(ScissorRect {
            x: 0,
            y: 20,
            width: 800,
            height: 71,
        })
    );
}

#[test]
fn test_scissor_from_clip_outside_viewport_is_culled() {
    let viewport = Size::new(800.0, 600.0);
    assert_eq!(
        ScissorRect::from_clip([900.0, 0.0, 1000.0, 100.0], viewport),
        ClipScissor::Culled
    );
}

#[test]
fn test_scissor_intersection_returns_overlap() {
    let a = ScissorRect {
        x: 10,
        y: 20,
        width: 100,
        height: 80,
    };
    let b = ScissorRect {
        x: 50,
        y: 10,
        width: 40,
        height: 50,
    };

    assert_eq!(
        a.intersect(b),
        Some(ScissorRect {
            x: 50,
            y: 20,
            width: 40,
            height: 40,
        })
    );
}

#[test]
fn test_scissor_intersection_culls_disjoint_rects() {
    let a = ScissorRect {
        x: 0,
        y: 0,
        width: 10,
        height: 10,
    };
    let b = ScissorRect {
        x: 20,
        y: 20,
        width: 10,
        height: 10,
    };

    assert_eq!(a.intersect(b), None);
}

#[test]
fn test_draw_batches_merge_adjacent_matching_scissors() {
    let viewport = Size::new(800.0, 600.0);
    let clip = [10.0, 20.0, 110.0, 120.0];
    let mut batches = Vec::new();

    DrawBatch::push(
        &mut batches,
        GeometryPipeline::Unified,
        clip,
        viewport,
        false,
        0,
        6,
    );
    DrawBatch::push(
        &mut batches,
        GeometryPipeline::Unified,
        clip,
        viewport,
        false,
        6,
        12,
    );

    assert_eq!(
        batches,
        vec![DrawBatch::Geometry {
            pipeline: GeometryPipeline::Unified,
            scissor: Some(ScissorRect {
                x: 10,
                y: 20,
                width: 100,
                height: 100,
            }),
            is_opaque: false,
            no_depth: false,
            start_index: 0,
            end_index: 12,
        }]
    );
}

#[test]
fn test_draw_batches_keep_different_opacity_separate() {
    // B.7.c: `is_opaque` is a coalesce-key dimension. Two adjacent
    // pushes that agree on pipeline + scissor but disagree on opacity
    // must stay in two batches so the dispatcher can bind a different
    // pipeline variant for each (B.5.3).
    let viewport = Size::new(800.0, 600.0);
    let clip = [10.0, 20.0, 110.0, 120.0];
    let mut batches = Vec::new();

    DrawBatch::push(
        &mut batches,
        GeometryPipeline::Unified,
        clip,
        viewport,
        true,
        0,
        6,
    );
    DrawBatch::push(
        &mut batches,
        GeometryPipeline::Unified,
        clip,
        viewport,
        false,
        6,
        12,
    );

    assert_eq!(batches.len(), 2);
    assert!(matches!(
        batches[0],
        DrawBatch::Geometry {
            is_opaque: true,
            ..
        }
    ));
    assert!(matches!(
        batches[1],
        DrawBatch::Geometry {
            is_opaque: false,
            ..
        }
    ));
}

#[test]
fn test_draw_batches_keep_different_scissors_separate() {
    let viewport = Size::new(800.0, 600.0);
    let mut batches = Vec::new();

    DrawBatch::push(
        &mut batches,
        GeometryPipeline::Unified,
        [10.0, 10.0, 50.0, 50.0],
        viewport,
        false,
        0,
        6,
    );
    DrawBatch::push(
        &mut batches,
        GeometryPipeline::Unified,
        [20.0, 20.0, 60.0, 60.0],
        viewport,
        false,
        6,
        12,
    );

    assert_eq!(batches.len(), 2);
    let DrawBatch::Geometry {
        start_index,
        end_index,
        ..
    } = batches[0]
    else {
        panic!("expected geometry batch");
    };
    assert_eq!(start_index, 0);
    assert_eq!(end_index, 6);
    let DrawBatch::Geometry {
        start_index,
        end_index,
        ..
    } = batches[1]
    else {
        panic!("expected geometry batch");
    };
    assert_eq!(start_index, 6);
    assert_eq!(end_index, 12);
}

#[test]
fn test_draw_batches_keep_different_geometry_pipelines_separate() {
    let viewport = Size::new(800.0, 600.0);
    let clip = [10.0, 20.0, 110.0, 120.0];
    let mut batches = Vec::new();

    DrawBatch::push(
        &mut batches,
        GeometryPipeline::Unified,
        clip,
        viewport,
        false,
        0,
        6,
    );
    DrawBatch::push(
        &mut batches,
        GeometryPipeline::RoundedRect,
        clip,
        viewport,
        false,
        6,
        12,
    );

    assert_eq!(batches.len(), 2);
    assert!(matches!(
        batches[0],
        DrawBatch::Geometry {
            pipeline: GeometryPipeline::Unified,
            ..
        }
    ));
    assert!(matches!(
        batches[1],
        DrawBatch::Geometry {
            pipeline: GeometryPipeline::RoundedRect,
            ..
        }
    ));
}

#[test]
fn test_draw_batch_blur_composite_does_not_coalesce_with_geometry() {
    let viewport = Size::new(800.0, 600.0);
    let mut batches = Vec::new();

    DrawBatch::push(
        &mut batches,
        GeometryPipeline::Unified,
        [0.0, 0.0, 100.0, 100.0],
        viewport,
        false,
        0,
        6,
    );
    DrawBatch::push_blur_composite(
        &mut batches,
        [0.0, 0.0, 100.0, 100.0],
        viewport,
        0,
        [10.0, 10.0, 50.0, 50.0],
    );
    DrawBatch::push(
        &mut batches,
        GeometryPipeline::Unified,
        [0.0, 0.0, 100.0, 100.0],
        viewport,
        false,
        6,
        12,
    );

    assert_eq!(batches.len(), 3);
    assert!(matches!(batches[0], DrawBatch::Geometry { .. }));
    assert!(matches!(batches[1], DrawBatch::BlurComposite { .. }));
    assert!(matches!(batches[2], DrawBatch::Geometry { .. }));
}

#[test]
fn test_draw_batch_static_graphic_composite_does_not_coalesce_with_geometry() {
    let viewport = Size::new(800.0, 600.0);
    let mut batches = Vec::new();

    DrawBatch::push(
        &mut batches,
        GeometryPipeline::Unified,
        [0.0, 0.0, 100.0, 100.0],
        viewport,
        false,
        0,
        6,
    );
    DrawBatch::push_static_graphic_composite(
        &mut batches,
        [0.0, 0.0, 100.0, 100.0],
        viewport,
        0,
        [10.0, 10.0, 26.0, 26.0],
    );
    DrawBatch::push(
        &mut batches,
        GeometryPipeline::Unified,
        [0.0, 0.0, 100.0, 100.0],
        viewport,
        false,
        6,
        12,
    );

    assert_eq!(batches.len(), 3);
    assert!(matches!(batches[0], DrawBatch::Geometry { .. }));
    assert!(matches!(
        batches[1],
        DrawBatch::StaticGraphicComposite { .. }
    ));
    assert!(matches!(batches[2], DrawBatch::Geometry { .. }));
}

#[test]
fn test_static_graphic_resolve_plan_uses_native_1x_target() {
    let graphic = static_graphic_primitive(16.0, 16.0, GraphicQuality::Automatic);
    let plan = static_graphic_resolve_plan(&graphic, 1.0).expect("visible graphic");

    assert_eq!(plan.target_width, 16);
    assert_eq!(plan.target_height, 16);
    assert_eq!(plan.transform.sx, 16.0 / 44.0);
    assert_eq!(plan.transform.sy, 16.0 / 44.0);
}

#[test]
fn test_static_graphic_resolve_plan_uses_native_2x_size() {
    let graphic = static_graphic_primitive(16.0, 16.0, GraphicQuality::Automatic);
    let plan = static_graphic_resolve_plan(&graphic, 2.0).expect("visible graphic");

    assert_eq!(plan.target_width, 32);
    assert_eq!(plan.target_height, 32);
    assert_eq!(plan.transform.sx, 32.0 / 44.0);
    assert_eq!(plan.transform.sy, 32.0 / 44.0);
}

#[test]
fn test_static_graphic_cache_key_includes_raster_inputs_but_excludes_opacity() {
    let a = static_graphic_primitive(16.0, 16.0, GraphicQuality::Automatic);
    let b = static_graphic_primitive(16.0, 16.0, GraphicQuality::Artwork);
    let faded = a.clone().opacity(0.25);
    let a_key = StaticGraphicCacheKey::new(&a, 16, 16, 1.0);
    let size_key = StaticGraphicCacheKey::new(&a, 64, 48, 1.0);
    let scale_key = StaticGraphicCacheKey::new(&a, 32, 32, 2.0);
    let quality_key = StaticGraphicCacheKey::new(&b, 16, 16, 1.0);
    let faded_key = StaticGraphicCacheKey::new(&faded, 16, 16, 1.0);

    assert_ne!(a_key, size_key);
    assert_ne!(a_key, scale_key);
    assert_ne!(a_key, quality_key);
    assert_eq!(
        a_key, faded_key,
        "opacity is a composite uniform and must not fragment the raster cache",
    );
}

#[test]
fn test_static_graphic_placement_preserves_view_box_margins_from_layout_bounds() {
    let transform = static_graphic_resvg_transform(
        Size::new(44.0, 22.0),
        Size::new(16.0, 16.0),
        GraphicFit::Contain,
        1.0,
    );

    assert_eq!(transform.sx, 16.0 / 44.0);
    assert_eq!(transform.sy, 16.0 / 44.0);
    assert_eq!(transform.tx, 0.0);
    assert_eq!(transform.ty, 4.0);
}

fn static_graphic_primitive(
    width: f32,
    height: f32,
    quality: GraphicQuality,
) -> StaticGraphicPrimitive {
    let document = std::sync::Arc::new(
        crate::graphic::GraphicDocument::from_svg(
            r##"<svg width="44" height="44" viewBox="0 0 44 44">
                <path d="M0 0H44V44H0Z" fill="#fff"/>
            </svg>"##,
            crate::graphic::GraphicIntent::Logo,
        )
        .unwrap(),
    );
    StaticGraphicPrimitive::new(document, Rect::from_xywh(0.0, 0.0, width, height)).quality(quality)
}

// ---------- Audit E1: classifier / tessellator cross-check ----------
//
// Post-C.1.3.5 the v2 dispatcher binds the pipeline + vertex buffer
// from `batch_sort::pipeline_for` BEFORE tessellation runs, while the
// `tessellate_*` helpers write vertices into whichever scratch stream
// their implementation targets. If the two ever disagree, the draw
// call binds pipeline/buffer A while its indices address stream B —
// the primitive renders blank or as garbage (the Text-vs-LineAA and
// Shadow classification bugs were exactly this failure mode, and
// audit E1 found `Primitive::Circle` in the same state). The
// cross-check below tessellates a representative instance of every
// geometry variant and asserts the stream that grew matches the
// classifier's tier.

/// Where a primitive's geometry is expected to land when
/// `tessellate_primitive` runs.
enum TessellationExpectation {
    /// The primitive writes vertices into the scratch stream owned by
    /// the [`GeometryPipeline`] that `pipeline_for` classifies it
    /// into. The cross-check asserts observed-stream == classifier.
    GeometryStream,
    /// The primitive never reaches `tessellate_primitive`'s geometry
    /// arms — it dispatches through a bespoke path (group recursion,
    /// scratch-pass composite, backdrop sub-pass split, per-id shader
    /// pipeline, or static-graphic resolve job). Its
    /// `tessellate_primitive` arm must emit NOTHING into any stream.
    Bespoke,
}

/// Exhaustive variant -> expectation mapping. No wildcard arm: adding
/// a `Primitive` variant fails compilation here until its
/// classification contract is recorded.
fn tessellation_expectation_for(prim: &Primitive) -> TessellationExpectation {
    match prim {
        Primitive::Rect(_)
        | Primitive::Circle(_)
        | Primitive::Line(_)
        | Primitive::Path(_)
        | Primitive::Text(_)
        | Primitive::Image(_)
        | Primitive::Shadow(_) => TessellationExpectation::GeometryStream,
        Primitive::Group(_)
        | Primitive::StaticGraphic(_)
        | Primitive::BackdropBlur(_)
        | Primitive::Shader(_) => TessellationExpectation::Bespoke,
    }
}

/// Tessellate `prim` into fresh scratch streams and report which
/// geometry pipeline's stream grew. `None` means no stream received
/// vertices. Panics if more than one stream grew — a primitive must
/// have exactly one geometry destination for classification to be
/// meaningful.
fn tessellation_target_for(
    renderer: &mut UnifiedRenderer,
    prim: &Primitive,
) -> Option<GeometryPipeline> {
    let white_uv = renderer.atlas.white_uv();
    let mut vertices: Vec<UnifiedVertex> = Vec::new();
    let mut rounded_rect_vertices: Vec<RoundedRectVertex> = Vec::new();
    let mut line_aa_vertices: Vec<LineAAVertex> = Vec::new();
    let mut path_aa_vertices: Vec<PathAAVertex> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    renderer.tessellate_primitive(
        prim,
        white_uv,
        1.0,
        [0.0, 0.0, 4096.0, 4096.0],
        &mut vertices,
        &mut rounded_rect_vertices,
        &mut line_aa_vertices,
        &mut path_aa_vertices,
        &mut indices,
    );
    let grown: Vec<GeometryPipeline> = [
        (!vertices.is_empty(), GeometryPipeline::Unified),
        (
            !rounded_rect_vertices.is_empty(),
            GeometryPipeline::RoundedRect,
        ),
        (!line_aa_vertices.is_empty(), GeometryPipeline::LineAA),
        (!path_aa_vertices.is_empty(), GeometryPipeline::PathAA),
    ]
    .iter()
    .filter_map(|&(grew, pipeline)| grew.then_some(pipeline))
    .collect();
    assert!(
        grown.len() <= 1,
        "primitive wrote into multiple scratch streams: {grown:?}"
    );
    grown.first().copied()
}

/// Representative instances covering every `Primitive` variant the
/// cross-check can construct without external state (a shader
/// registry entry is required for `Primitive::Shader`; its
/// `tessellate_primitive` arm is a documented no-op covered by the
/// exhaustive match in [`tessellation_expectation_for`]).
fn cross_check_cases() -> Vec<(&'static str, Primitive)> {
    use crate::layout::{CornerRadii, Point};
    use crate::render::primitives::{
        BackdropBlurPrimitive, CirclePrimitive, ImagePrimitive, LinePrimitive, PathCommand,
        PathPrimitive, RectPrimitive, ShadowPrimitive,
    };
    use crate::style::{Color, Shadow, Stroke};

    let image_document = std::sync::Arc::new(
        crate::image::ImageDocument::from_bytes(1, 1, 1.0, vec![255_u8; 4]).unwrap(),
    );
    let shadow = |corner_radii: CornerRadii, spread_radius: f32, inset: bool| {
        Primitive::Shadow(ShadowPrimitive::new(
            Rect::from_xywh(10.0, 10.0, 40.0, 40.0),
            corner_radii,
            Shadow {
                offset_x: 2.0,
                offset_y: 2.0,
                blur_radius: 0.0,
                spread_radius,
                color: Color::BLACK,
                inset,
            },
        ))
    };

    vec![
        (
            "sharp rect",
            Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 50.0, 50.0), Color::RED),
        ),
        (
            "rounded rect",
            Primitive::Rect(
                RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 50.0, 50.0))
                    .fill(Color::RED)
                    .corner_radii(CornerRadii::all(8.0)),
            ),
        ),
        (
            "filled circle",
            Primitive::Circle(
                CirclePrimitive::circle(Point::new(25.0, 25.0), 10.0).fill(Color::RED),
            ),
        ),
        (
            "stroked circle",
            Primitive::Circle(
                CirclePrimitive::circle(Point::new(25.0, 25.0), 10.0)
                    .stroke(Stroke::new(Color::RED, 2.0)),
            ),
        ),
        (
            "line",
            Primitive::Line(LinePrimitive::new(
                Point::new(0.0, 0.0),
                Point::new(20.0, 20.0),
                Stroke::new(Color::RED, 2.0),
            )),
        ),
        (
            "stroked path",
            Primitive::Path(
                PathPrimitive::new(vec![
                    PathCommand::MoveTo(Point::new(0.0, 0.0)),
                    PathCommand::LineTo(Point::new(20.0, 0.0)),
                    PathCommand::LineTo(Point::new(20.0, 20.0)),
                ])
                .stroke(Stroke::new(Color::RED, 2.0)),
            ),
        ),
        (
            "text",
            Primitive::Text(TextPrimitive::new("hi", Point::new(5.0, 5.0))),
        ),
        (
            "image",
            Primitive::Image(ImagePrimitive::new(
                image_document,
                Rect::from_xywh(0.0, 0.0, 8.0, 8.0),
            )),
        ),
        (
            "outset sharp shadow, no spread",
            shadow(CornerRadii::ZERO, 0.0, false),
        ),
        (
            // `tessellate_shadow` inflates corner radii by a positive
            // spread, pushing this into the rounded-rect SDF stream —
            // the classifier must follow (found by this cross-check).
            "outset sharp shadow, positive spread",
            shadow(CornerRadii::ZERO, 2.0, false),
        ),
        (
            "outset rounded shadow",
            shadow(CornerRadii::all(4.0), 0.0, false),
        ),
        ("inset shadow", shadow(CornerRadii::ZERO, 0.0, true)),
        (
            "group (bespoke recursion)",
            Primitive::Group(crate::render::GroupPrimitive::with_primitives(vec![
                Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED),
            ])),
        ),
        (
            "static graphic (bespoke resolve job)",
            Primitive::StaticGraphic(static_graphic_primitive(
                16.0,
                16.0,
                GraphicQuality::Automatic,
            )),
        ),
        (
            "backdrop blur (bespoke sub-pass split)",
            Primitive::BackdropBlur(BackdropBlurPrimitive::new(
                Rect::from_xywh(0.0, 0.0, 32.0, 32.0),
                CornerRadii::ZERO,
                8.0,
            )),
        ),
    ]
}

/// Audit E1: for every `Primitive` variant, the scratch stream the
/// tessellator writes into must match the pipeline tier
/// `batch_sort::pipeline_for` classifies the primitive into — the v2
/// dispatcher binds pipeline + vertex buffer from the classifier, so
/// any disagreement draws from the wrong buffer (blank/garbage
/// output). Bespoke variants must emit nothing through
/// `tessellate_primitive`.
#[test]
fn pipeline_classifier_matches_tessellation_target_for_every_variant() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let text_system = Arc::new(Mutex::new(TextSystem::new()));
    let mut renderer = UnifiedRenderer::new(
        Arc::clone(&fixture.device),
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        text_system,
        &crate::render::ShaderRegistry::new(),
    );

    for (name, prim) in cross_check_cases() {
        match tessellation_expectation_for(&prim) {
            TessellationExpectation::GeometryStream => {
                let classified = GeometryPipeline::from_tier(batch_sort::pipeline_for(&prim))
                    .expect("geometry primitives map to a geometry pipeline");
                let observed = tessellation_target_for(&mut renderer, &prim);
                assert_eq!(
                    observed,
                    Some(classified),
                    "`{name}`: tessellator wrote into the {observed:?} stream but \
                     `pipeline_for` classifies it as {classified:?} — the v2 dispatcher \
                     will bind the {classified:?} pipeline + vertex buffer against \
                     indices that address a different stream, rendering blank/garbage"
                );
            }
            TessellationExpectation::Bespoke => {
                let observed = tessellation_target_for(&mut renderer, &prim);
                assert_eq!(
                    observed, None,
                    "`{name}`: bespoke-dispatch primitives must not emit geometry \
                     through `tessellate_primitive` (they have dedicated paths); \
                     observed {observed:?}"
                );
            }
        }
    }
}

// ---------- E10: text-aware raster-snapshot sizing ----------

/// Pure-fold contract (audit E10): `paint_bounds_of_primitives` folds
/// measured text extents through the same authority the layer-tree
/// fold uses (`crate::damage::text_damage_bounds`, audit D3), recurses
/// into groups, and abstains (`None`) when visible text cannot be
/// measured — a snapshot sized without glyph extents would crop them.
#[test]
fn paint_bounds_fold_includes_measured_text_extents() {
    use crate::render::primitives::{RectPrimitive, TextPrimitive};
    use crate::style::Color;
    use crate::text::{TextMeasurer, TextSystem};

    let text_system = Arc::new(Mutex::new(TextSystem::new()));
    let measurer = TextMeasurer::from_shared(text_system);

    let rect = Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(60.0, 20.0, 16.0, 16.0)).fill(crate::style::Color::BLUE),
    );
    let mut text = TextPrimitive::new("##########", crate::layout::Point::new(20.0, 24.0));
    {
        let style = std::sync::Arc::make_mut(&mut text.style);
        style.color = Color::BLACK;
    }
    let text = Primitive::Text(text);

    let geometry_only = bounds_of_primitives(std::slice::from_ref(&rect)).expect("rect bounds");

    let folded = paint_bounds_of_primitives(&[rect.clone(), text.clone()], Some(&measurer))
        .expect("text+rect fold must produce bounds");
    assert!(
        folded.width() > geometry_only.width() + 20.0,
        "fold must include measured glyph extents well past the rect: \
         rect={geometry_only:?} folded={folded:?}"
    );

    // Text-only content folds to measured bounds (a text-only boundary
    // must be promotable).
    let text_only = paint_bounds_of_primitives(std::slice::from_ref(&text), Some(&measurer));
    assert!(
        text_only.is_some(),
        "text-only content must fold to measured bounds"
    );

    // Visible text without a measurer: abstain — promoting with
    // geometry-only bounds would crop glyphs.
    assert_eq!(
        paint_bounds_of_primitives(&[rect.clone(), text], None),
        None,
        "visible-but-unmeasurable text must poison the fold to None"
    );

    // Geometry-only content is unaffected by the measurer.
    assert_eq!(
        paint_bounds_of_primitives(std::slice::from_ref(&rect), None),
        Some(geometry_only)
    );
}

/// Group recursion: text nested inside a clipped group participates,
/// intersected by the clip — mirroring the D3 layer fold.
#[test]
fn paint_bounds_fold_recurses_into_groups_text_aware() {
    use crate::render::primitives::{GroupPrimitive, TextPrimitive};
    use crate::style::Color;
    use crate::text::{TextMeasurer, TextSystem};

    let text_system = Arc::new(Mutex::new(TextSystem::new()));
    let measurer = TextMeasurer::from_shared(text_system);

    let mut text = TextPrimitive::new("##########", crate::layout::Point::new(10.0, 10.0));
    {
        let style = std::sync::Arc::make_mut(&mut text.style);
        style.color = Color::BLACK;
    }
    let clip = Rect::from_xywh(0.0, 0.0, 30.0, 30.0);
    let group =
        Primitive::Group(GroupPrimitive::with_primitives(vec![Primitive::Text(text)]).clip(clip));

    let folded = paint_bounds_of_primitives(std::slice::from_ref(&group), Some(&measurer))
        .expect("clipped text group must fold to bounds");
    assert!(
        clip.contains_rect(&folded),
        "group clip must bound the folded text extents: clip={clip:?} folded={folded:?}"
    );

    // Unmeasurable text inside a group poisons the whole fold.
    let mut text2 = TextPrimitive::new("x", crate::layout::Point::new(0.0, 0.0));
    {
        let style = std::sync::Arc::make_mut(&mut text2.style);
        style.color = Color::BLACK;
    }
    let group2 = Primitive::Group(GroupPrimitive::with_primitives(vec![Primitive::Text(
        text2,
    )]));
    assert_eq!(
        paint_bounds_of_primitives(std::slice::from_ref(&group2), None),
        None
    );
}

/// Device-level promotion contract (audit E10): a text-only boundary
/// must produce text-aware `paint_bounds` on snapshot and enqueue a
/// raster capture after `PROMOTION_THRESHOLD` cache-hit frames.
/// Pre-E10 the fold skipped text entirely: `paint_bounds` stayed
/// `None` and a text-only boundary could never promote.
#[test]
fn text_only_boundary_promotes_with_text_aware_paint_bounds() {
    use crate::interaction::ElementId;
    use crate::render::BoundarySlice;
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;
    use crate::render::primitives::TextPrimitive;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let text_system = Arc::new(Mutex::new(TextSystem::new()));
    let mut renderer = UnifiedRenderer::new(
        Arc::clone(&fixture.device),
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        text_system,
        &crate::render::ShaderRegistry::new(),
    );

    let mut text = TextPrimitive::new("1,234.56", crate::layout::Point::new(20.0, 20.0));
    {
        let style = std::sync::Arc::make_mut(&mut text.style);
        style.color = Color::BLACK;
    }
    let primitives = vec![Primitive::Text(text)];
    let boundary_id = ElementId::next_unique();
    let slice = BoundarySlice {
        boundary_id,
        start: 0,
        end: 1,
        cache_hit: true,
        replay_delta: None,
    };
    let viewport = Size::new(200.0, 100.0);
    let scale_factor = 1.0;
    let cache_version =
        boundary_cache::CacheVersion::new(viewport, scale_factor, renderer.atlas.generation());
    let white_uv = renderer.atlas.white_uv();

    // Frame 1: cache_hit with no entry -> snapshot path populates the
    // cache (this is where paint_bounds is folded). Frames 2..=N: pure
    // cache hits bump the promotion counter; at PROMOTION_THRESHOLD a
    // capture job must be enqueued.
    for frame in 0..=u64::from(PROMOTION_THRESHOLD) {
        renderer.frame_counter = frame + 1;
        let mut vertices = Vec::new();
        let mut rounded_rect_vertices = Vec::new();
        let mut line_aa_vertices = Vec::new();
        let mut path_aa_vertices = Vec::new();
        let mut indices = Vec::new();
        let mut batches = Vec::new();
        let handled = renderer.try_handle_boundary_slice(
            &slice,
            &primitives,
            white_uv,
            scale_factor,
            UnifiedVertex::NO_CLIP,
            viewport,
            &mut vertices,
            &mut rounded_rect_vertices,
            &mut line_aa_vertices,
            &mut path_aa_vertices,
            &mut indices,
            &mut batches,
            cache_version,
        );
        assert!(handled, "text slices are cacheable and must be handled");
    }

    let entry = renderer
        .boundary_geometry_cache
        .get(&boundary_id)
        .expect("snapshot path must populate the geometry cache");
    let paint_bounds = entry.paint_bounds.expect(
        "a text-only boundary must fold measured text extents into \
         paint_bounds — None blocks promotion forever (audit E10)",
    );
    assert!(
        paint_bounds.width() > 0.0 && paint_bounds.height() > 0.0,
        "text paint_bounds must be non-degenerate, got {paint_bounds:?}"
    );

    let job = renderer
        .scratch_boundary_raster_capture_jobs
        .iter()
        .find(|job| job.boundary_id == boundary_id)
        .expect(
            "after PROMOTION_THRESHOLD cache-hit frames a raster capture \
             job must be enqueued for the text-only boundary",
        );
    assert_eq!(job.paint_bounds, paint_bounds);
}

/// Device-level audit C-020 contract: a slice preserved under a clip
/// arrives as ONE clip-only `Group` wrapper (pop_clip's slice-aware
/// drain). The renderer must unwrap it — the children are the
/// cacheable body, the wrapper's clip becomes the scissor — so the
/// retained-geometry pipeline engages for boundaries inside
/// ScrollView / VirtualGrid clips: snapshot on the first cache-hit
/// frame, `DrawBatch::BoundaryGeometry` replay (scissored to the clip)
/// on subsequent ones.
#[test]
fn clip_wrapped_boundary_slice_replays_retained_geometry_with_clip_scissor() {
    use crate::interaction::ElementId;
    use crate::render::BoundarySlice;
    use crate::render::primitives::GroupPrimitive;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let text_system = Arc::new(Mutex::new(TextSystem::new()));
    let mut renderer = UnifiedRenderer::new(
        Arc::clone(&fixture.device),
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        text_system,
        &crate::render::ShaderRegistry::new(),
    );

    // The pop_clip wrapper shape: content overflows the 100x50 clip.
    let clip = crate::layout::Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
    let content = Primitive::filled_rect(
        crate::layout::Rect::from_xywh(0.0, 0.0, 80.0, 200.0),
        Color::RED,
    );
    let primitives = vec![Primitive::Group(
        GroupPrimitive::with_primitives(vec![content]).clip(clip),
    )];
    let boundary_id = ElementId::next_unique();
    let slice = BoundarySlice {
        boundary_id,
        start: 0,
        end: 1,
        cache_hit: true,
        replay_delta: None,
    };
    let viewport = Size::new(200.0, 100.0);
    let scale_factor = 1.0;
    let cache_version =
        boundary_cache::CacheVersion::new(viewport, scale_factor, renderer.atlas.generation());
    let white_uv = renderer.atlas.white_uv();

    let run_frame = |renderer: &mut UnifiedRenderer, frame: u64| -> (bool, Vec<DrawBatch>) {
        renderer.frame_counter = frame;
        let mut vertices = Vec::new();
        let mut rounded_rect_vertices = Vec::new();
        let mut line_aa_vertices = Vec::new();
        let mut path_aa_vertices = Vec::new();
        let mut indices = Vec::new();
        let mut batches = Vec::new();
        let handled = renderer.try_handle_boundary_slice(
            &slice,
            &primitives,
            white_uv,
            scale_factor,
            UnifiedVertex::NO_CLIP,
            viewport,
            &mut vertices,
            &mut rounded_rect_vertices,
            &mut line_aa_vertices,
            &mut path_aa_vertices,
            &mut indices,
            &mut batches,
            cache_version,
        );
        (handled, batches)
    };

    // Frame 1: cache_hit with no entry -> the unwrap must make the
    // slice cacheable (a raw Group is not) and the snapshot path must
    // populate the cache from the wrapper's CHILDREN.
    let (handled, _batches) = run_frame(&mut renderer, 1);
    assert!(
        handled,
        "a clip-wrapped slice must be unwrapped and handled — declining \
         means the whole retained-geometry pipeline stays unreachable \
         inside scrollables (audit C-020)",
    );
    assert!(
        renderer.boundary_geometry_cache.contains_key(&boundary_id),
        "snapshot frame must populate the geometry cache for the wrapper's body",
    );

    // Frame 2: replay from retained slots. Every emitted
    // BoundaryGeometry batch must carry the wrapper clip's scissor so
    // the overflowing content stays clipped without a clip group in
    // the stream.
    let (handled, batches) = run_frame(&mut renderer, 2);
    assert!(handled, "second cache-hit frame must replay");
    let geometry_batches: Vec<_> = batches
        .iter()
        .filter_map(|batch| match batch {
            DrawBatch::BoundaryGeometry { scissor, .. } => Some(*scissor),
            _ => None,
        })
        .collect();
    assert!(
        !geometry_batches.is_empty(),
        "replay frame must emit BoundaryGeometry batches; got {batches:?}",
    );
    let expected = match ScissorRect::from_clip([0.0, 0.0, 100.0, 50.0], viewport) {
        ClipScissor::Clipped(scissor) => scissor,
        other => panic!("test clip must map to a real scissor, got {other:?}"),
    };
    for scissor in geometry_batches {
        assert_eq!(
            scissor,
            Some(expected),
            "replayed boundary geometry must be scissored to the slice \
             wrapper's clip (audit C-020)",
        );
    }
}

// ---------- audit C-020 regression: scissors must stay inside the pass attachment ----------

/// Build a renderer on the fixture device with a device-local
/// uncaptured-error counter installed.
///
/// The counter is device-local rather than the process-wide
/// [`crate::graphics::gpu_uncaptured_error_count`] seam because the
/// C-068 pin test (`graphics::context`) deliberately fires an
/// uncaptured error in this same test process — an equality assertion
/// against the global counter would race with it under the parallel
/// test runner. The handler shape matches the production v0.22.5
/// log-and-degrade handler: count, log, continue.
fn renderer_with_error_counter(
    fixture: &test_gpu_fixture::TestGpuFixture,
) -> (UnifiedRenderer, Arc<std::sync::atomic::AtomicU64>) {
    let errors = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let sink = Arc::clone(&errors);
    fixture
        .device
        .on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            sink.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            eprintln!("uncaptured wgpu error: {error}");
        }));
    let text_system = Arc::new(Mutex::new(TextSystem::new()));
    let renderer = UnifiedRenderer::new(
        Arc::clone(&fixture.device),
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        text_system,
        &crate::render::ShaderRegistry::new(),
    );
    (renderer, errors)
}

/// A render-attachment texture + view at the given pixel size.
fn scissor_test_target(
    fixture: &test_gpu_fixture::TestGpuFixture,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = fixture.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("kui scissor clamp test target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

/// Encode + submit one full renderer frame, then drain the device so
/// any validation error has reached the uncaptured handler before the
/// caller asserts on the counter.
#[allow(clippy::too_many_arguments)]
fn render_scissor_test_frame(
    fixture: &test_gpu_fixture::TestGpuFixture,
    renderer: &mut UnifiedRenderer,
    texture: &wgpu::Texture,
    view: &wgpu::TextureView,
    primitives: &[Primitive],
    slices: &[crate::render::BoundarySlice],
    viewport: Size,
) {
    let mut encoder = fixture
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kui scissor clamp test encoder"),
        });
    renderer.render(
        &mut encoder,
        view,
        texture,
        primitives,
        viewport,
        1.0,
        None,
        slices,
    );
    fixture.queue.submit(std::iter::once(encoder.finish()));
    let _ = fixture.device.poll(wgpu::PollType::wait_indefinitely());
    renderer.finalize_frame();
}

/// The client-app regression stream shape (audit C-020 regression): a
/// boundary slice preserved under a wrapper clip whose rect extends
/// past the viewport — chart content below the fold.
fn clip_past_viewport_boundary_stream() -> (Vec<Primitive>, crate::render::BoundarySlice) {
    use crate::render::BoundarySlice;
    use crate::render::primitives::GroupPrimitive;
    use crate::style::Color;

    // Viewport is 800x600; the clip reaches 880x680.
    let clip = crate::layout::Rect::from_xywh(80.0, 40.0, 800.0, 640.0);
    let content = Primitive::filled_rect(
        crate::layout::Rect::from_xywh(100.0, 60.0, 120.0, 80.0),
        Color::RED,
    );
    let primitives = vec![Primitive::Group(
        GroupPrimitive::with_primitives(vec![content]).clip(clip),
    )];
    let slice = BoundarySlice {
        boundary_id: crate::interaction::ElementId::next_unique(),
        start: 0,
        end: 1,
        cache_hit: true,
        replay_delta: None,
    };
    (primitives, slice)
}

/// Device-level regression pin (audit C-020 regression): a boundary
/// recorded under a wrapper clip stores viewport-space segment
/// scissors; on promotion the raster capture pass replays those
/// segments into a paint_bounds-sized (quantised) scratch texture.
/// Unclamped, the stored scissor escapes the far smaller capture
/// attachment and wgpu rejects the frame's WHOLE command buffer at
/// submit:
///
/// ```text
/// In a set_scissor_rect command: Scissor Rect { x: 80, y: 40, w: 720,
/// h: 560 } is not contained in the render target (128, 128, 1)
/// ```
///
/// — the exact shape client-app logged as constant black flicker while
/// zooming a chart (first windowed run on v0.23.5). The capture pass
/// must translate the scissor into scratch-local space and clamp it to
/// the attachment: zero uncaptured errors.
#[test]
fn promoted_clipped_boundary_capture_pass_keeps_scissors_inside_snapshot_target() {
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let (primitives, slice) = clip_past_viewport_boundary_stream();
    let viewport = Size::new(800.0, 600.0);
    let (texture, view) = scissor_test_target(&fixture, 800, 600);

    // Frame 1 snapshots the boundary (segments store the wrapper-clip
    // scissor in viewport space); each following frame is a cache hit.
    // The hit that reaches PROMOTION_THRESHOLD enqueues the raster
    // capture job, and the same frame's pass renders it into the
    // quantised 128x128 scratch — where the unclamped scissor fails
    // validation.
    for _ in 0..=u64::from(PROMOTION_THRESHOLD) {
        render_scissor_test_frame(
            &fixture,
            &mut renderer,
            &texture,
            &view,
            &primitives,
            std::slice::from_ref(&slice),
            viewport,
        );
    }

    assert!(
        renderer.boundary_raster_cache.contains(slice.boundary_id),
        "the capture pass must have promoted the boundary — without a \
         snapshot the zero-error assertion below is vacuous",
    );
    assert_eq!(
        errors.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "the raster capture pass must clamp viewport-space segment \
         scissors to the snapshot attachment; every escaped scissor \
         rejects the frame's whole command buffer at submit (black \
         frame, audit C-020 regression)",
    );
}

/// Device-level regression pin (audit C-020 regression, stale-scissor
/// arm): retained `BoundaryGeometry` batches replay their
/// snapshot-time scissor verbatim. When the pass attachment is
/// smaller than the viewport the scissors were built against (surface
/// size diverging from the tracked viewport during a live resize),
/// the unclamped replay rejects the whole command buffer. The encode
/// choke point must clamp every scissor to the actual attachment
/// extent: zero uncaptured errors, content simply clipped.
#[test]
fn retained_boundary_replay_to_smaller_target_keeps_scissors_inside_attachment() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let (primitives, slice) = clip_past_viewport_boundary_stream();
    let viewport = Size::new(800.0, 600.0);

    // Two matched-size frames: snapshot, then a clean retained replay.
    let (texture, view) = scissor_test_target(&fixture, 800, 600);
    for _ in 0..2 {
        render_scissor_test_frame(
            &fixture,
            &mut renderer,
            &texture,
            &view,
            &primitives,
            std::slice::from_ref(&slice),
            viewport,
        );
    }
    assert_eq!(
        errors.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "baseline frames at matched viewport/attachment sizes must be clean",
    );

    // The attachment shrinks; the viewport — and with it CacheVersion,
    // so the retained scissors survive — does not. The stored
    // {80,40,720,560} scissor now escapes the 400x300 target.
    let (small_texture, small_view) = scissor_test_target(&fixture, 400, 300);
    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &small_texture,
        &small_view,
        &primitives,
        std::slice::from_ref(&slice),
        viewport,
    );
    assert_eq!(
        errors.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "replaying retained boundary geometry to a smaller attachment \
         must clamp scissors at encode time instead of failing \
         validation and dropping the frame (audit C-020 regression)",
    );
}
