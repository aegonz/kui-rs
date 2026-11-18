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
            uniform_override: None,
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

/// The uniform override is the bind group that positions a batch's
/// vertices, so batches that disagree on it must not merge: two drifting
/// boundary slices drawn uncached back to back each keep their own offset.
#[test]
fn test_draw_batches_keep_different_uniform_overrides_separate() {
    let viewport = Size::new(800.0, 600.0);
    let mut batches = Vec::new();
    let mut push = |uniform_override: Option<u32>, start_index: u32, end_index: u32| {
        DrawBatch::push_with_depth_mode(
            &mut batches,
            GeometryPipeline::Unified,
            UnifiedVertex::NO_CLIP,
            viewport,
            false,
            true,
            uniform_override,
            start_index,
            end_index,
        );
    };
    push(Some(0), 0, 6);
    push(Some(0), 6, 12);
    push(Some(1), 12, 18);
    push(None, 18, 24);

    let ranges: Vec<(Option<u32>, u32, u32)> = batches
        .iter()
        .map(|batch| match *batch {
            DrawBatch::Geometry {
                uniform_override,
                start_index,
                end_index,
                ..
            } => (uniform_override, start_index, end_index),
            ref other => panic!("expected geometry batch, got {other:?}"),
        })
        .collect();
    assert_eq!(
        ranges,
        vec![(Some(0), 0, 12), (Some(1), 12, 18), (None, 18, 24)],
        "equal overrides merge; a different override, or none, starts a new batch"
    );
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
        PathPrimitive, RectPrimitive, ShadowPrimitive, TextPrimitive,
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
        crate::graphics::GpuErrorCount::default(),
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
        crate::graphics::GpuErrorCount::default(),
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
        capture_id: crate::render::BoundaryCaptureId::next(),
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
        submit_queued_copies(&mut renderer);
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
    assert_eq!(job.capture_bounds, paint_bounds);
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
        crate::graphics::GpuErrorCount::default(),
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
        capture_id: crate::render::BoundaryCaptureId::next(),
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
        submit_queued_copies(renderer);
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

/// Build a renderer on the fixture device with the production error handler
/// installed ([`crate::graphics::install_gpu_error_handlers`]: count, log,
/// continue), and return the device's count.
///
/// The count is the fixture device's own, so the C-068 pin tests
/// (`graphics::context`), which fire uncaptured errors on devices of their
/// own in this same test process, never move it.
///
/// The renderer reads that count as a window's renderer reads its device's:
/// an error the device reports makes its next frame drop what it retained.
/// A device has one handler, so the renderer built here last is the one
/// whose count the device's errors reach.
fn renderer_with_error_counter(
    fixture: &test_gpu_fixture::TestGpuFixture,
) -> (UnifiedRenderer, crate::graphics::GpuErrorCount) {
    let errors = crate::graphics::install_gpu_error_handlers(&fixture.device);
    let text_system = Arc::new(Mutex::new(TextSystem::new()));
    let renderer = UnifiedRenderer::new(
        Arc::clone(&fixture.device),
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        text_system,
        &crate::render::ShaderRegistry::new(),
        errors.clone(),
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
    render_scissor_test_frame_at_scale(
        fixture, renderer, texture, view, primitives, slices, viewport, 1.0,
    );
}

/// [`render_scissor_test_frame`] at `scale_factor` physical pixels to the
/// logical one. `viewport` is in physical pixels at any scale.
#[allow(clippy::too_many_arguments)]
fn render_scissor_test_frame_at_scale(
    fixture: &test_gpu_fixture::TestGpuFixture,
    renderer: &mut UnifiedRenderer,
    texture: &wgpu::Texture,
    view: &wgpu::TextureView,
    primitives: &[Primitive],
    slices: &[crate::render::BoundarySlice],
    viewport: Size,
    scale_factor: f32,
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
        scale_factor,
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
        capture_id: crate::render::BoundaryCaptureId::next(),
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
    // The loop below counts frames from the snapshot to the promotion. A
    // stall on a loaded machine must not defer the snapshot to a later
    // frame (V1-D18) and leave the run one frame short of the capture.
    renderer.set_population_budget(std::time::Duration::MAX);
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
        errors.get(),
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
    // The first frame must snapshot for the later ones to replay. A stall on
    // a loaded machine must not defer that population (V1-D18) and leave
    // every frame below drawing uncached, with no retained scissor to clamp.
    renderer.set_population_budget(std::time::Duration::MAX);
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
    assert!(
        renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id),
        "the baseline frames retained the boundary's geometry",
    );
    assert_eq!(
        errors.get(),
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
        errors.get(),
        0,
        "replaying retained boundary geometry to a smaller attachment \
         must clamp scissors at encode time instead of failing \
         validation and dropping the frame (audit C-020 regression)",
    );
}

// ---------- V1-D14: a skipped frame must not leave stale retained geometry ----------

/// End a frame whose slices were handed to the boundary path one by one, as
/// far as its populations go: record the copies they queued and submit them,
/// as a rendered frame does ahead of its main pass. From here on the entries
/// can be replayed.
///
/// Those slices tessellated into vectors of their own, so the copies carry
/// whatever the renderer's frame buffers hold in those places, and the
/// buffers are sized here to hold them. This is for a test that counts
/// batches and blocks. One that reads pixels renders its frames.
fn submit_queued_copies(renderer: &mut UnifiedRenderer) {
    let mut vertices = [0; GeometryPipeline::ALL.len()];
    let mut indices = 0;
    for copy in &renderer.scratch_population_copies {
        for pipeline in GeometryPipeline::ALL {
            let slot = pipeline.slot();
            let end = copy.vertex_source[slot] + copy.blocks.vertex[slot].len();
            vertices[slot] = vertices[slot].max(end.div_ceil(pipeline.vertex_stride()));
        }
        let end = copy.index_source + copy.blocks.index.len();
        indices = indices.max(end.div_ceil(std::mem::size_of::<u32>()));
    }
    renderer.ensure_vertex_capacity(vertices[GeometryPipeline::Unified.slot()]);
    renderer.ensure_rounded_rect_vertex_capacity(vertices[GeometryPipeline::RoundedRect.slot()]);
    renderer.ensure_line_aa_vertex_capacity(vertices[GeometryPipeline::LineAA.slot()]);
    renderer.ensure_path_aa_vertex_capacity(vertices[GeometryPipeline::PathAA.slot()]);
    renderer.ensure_index_capacity(indices);
    let mut encoder = renderer
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    renderer.encode_population_copies(&mut encoder);
    renderer.queue.submit(std::iter::once(encoder.finish()));
}

/// Run one frame's cache-hit `slices` through the boundary path at a 200x100
/// viewport, and end the frame for its populations
/// ([`submit_queued_copies`]). Returns, per slice, how many retained-geometry
/// replays (`DrawBatch::BoundaryGeometry`) it emitted: zero means the slice
/// was tessellated afresh and populated its cache entry.
fn boundary_replays_in_frame(
    renderer: &mut UnifiedRenderer,
    frame: u64,
    primitives: &[Primitive],
    slices: &[crate::render::BoundarySlice],
) -> Vec<usize> {
    let viewport = Size::new(200.0, 100.0);
    let scale_factor = 1.0;
    let cache_version =
        boundary_cache::CacheVersion::new(viewport, scale_factor, renderer.atlas.generation());
    let white_uv = renderer.atlas.white_uv();
    renderer.frame_counter = frame;
    let replays = slices
        .iter()
        .map(|slice| {
            let mut vertices = Vec::new();
            let mut rounded_rect_vertices = Vec::new();
            let mut line_aa_vertices = Vec::new();
            let mut path_aa_vertices = Vec::new();
            let mut indices = Vec::new();
            let mut batches = Vec::new();
            let handled = renderer.try_handle_boundary_slice(
                slice,
                primitives,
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
            assert!(handled, "a cache-hit rect slice is cacheable");
            batches
                .iter()
                .filter(|batch| matches!(batch, DrawBatch::BoundaryGeometry { .. }))
                .count()
        })
        .collect();
    submit_queued_copies(renderer);
    replays
}

/// The GPU vertex and index slots of a boundary's retained geometry, per
/// pipeline it holds a vertex block of, or `None` when it has no cache
/// entry.
fn boundary_slots(
    renderer: &UnifiedRenderer,
    id: crate::interaction::ElementId,
) -> Option<Vec<(slot_allocator::SlotRange, slot_allocator::SlotRange)>> {
    renderer.boundary_geometry_cache.get(&id).map(|entry| {
        entry
            .blocks
            .vertex
            .iter()
            .filter(|block| !block.is_empty())
            .map(|block| (*block, entry.blocks.index))
            .collect()
    })
}

/// Device-level pin (KUI v2 V1-D14): the compositor skips a frame whose
/// damage is empty or whose acquire failed, so the renderer never renders
/// it. A boundary that frame re-captured (`cache_hit = false`) must lose its
/// retained geometry anyway. Otherwise the next frame, a cache hit against
/// the skipped frame, replays the geometry from before the re-capture: a
/// boundary that changed outside the viewport and then slides into view
/// would show its old content until its next repaint.
#[test]
fn a_boundary_recaptured_in_a_skipped_frame_is_not_replayed_from_stale_geometry() {
    use crate::interaction::ElementId;
    use crate::render::{BoundaryCaptureId, BoundarySlice};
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
        crate::graphics::GpuErrorCount::default(),
    );

    let recaptured_id = ElementId::next_unique();
    let stable_id = ElementId::next_unique();
    let stream = |recaptured_color: Color| {
        vec![
            Primitive::filled_rect(
                crate::layout::Rect::from_xywh(10.0, 10.0, 40.0, 40.0),
                recaptured_color,
            ),
            Primitive::filled_rect(
                crate::layout::Rect::from_xywh(100.0, 10.0, 40.0, 40.0),
                Color::GREEN,
            ),
        ]
    };
    // The stable boundary is one capture throughout. The other one is
    // captured RED, and captured again BLUE in the skipped frame.
    let stable_capture = BoundaryCaptureId::next();
    let (red_capture, blue_capture) = (BoundaryCaptureId::next(), BoundaryCaptureId::next());
    let slices = |recaptured_capture: BoundaryCaptureId, recaptured_hit: bool| {
        [
            BoundarySlice {
                boundary_id: recaptured_id,
                capture_id: recaptured_capture,
                start: 0,
                end: 1,
                cache_hit: recaptured_hit,
                replay_delta: None,
            },
            BoundarySlice {
                boundary_id: stable_id,
                capture_id: stable_capture,
                start: 1,
                end: 2,
                cache_hit: true,
                replay_delta: None,
            },
        ]
    };

    // Frame 1 populates both boundaries. Frame 2 replays both.
    let red = stream(Color::RED);
    assert_eq!(
        boundary_replays_in_frame(&mut renderer, 1, &red, &slices(red_capture, true)),
        [0, 0]
    );
    let replays = boundary_replays_in_frame(&mut renderer, 2, &red, &slices(red_capture, true));
    assert!(
        replays.iter().all(|&count| count > 0),
        "both boundaries replay retained geometry before the skip; got {replays:?}"
    );
    let slots_before = boundary_slots(&renderer, recaptured_id).expect("populated in frame 1");

    // Frame 3 re-captures one boundary (it is BLUE now) and is skipped: the
    // renderer gets its slice list and nothing else.
    renderer.note_skipped_frame(&slices(blue_capture, false));
    assert_eq!(
        boundary_slots(&renderer, recaptured_id),
        None,
        "the skipped frame re-captured this boundary, so its retained geometry is stale"
    );
    assert!(
        boundary_slots(&renderer, stable_id).is_some(),
        "a boundary the skipped frame replayed keeps its retained geometry"
    );

    // Frame 4 is a cache hit against frame 3. The re-captured boundary must
    // populate from the BLUE stream, not replay the RED slots.
    let blue = stream(Color::BLUE);
    let replays = boundary_replays_in_frame(&mut renderer, 4, &blue, &slices(blue_capture, true));
    assert_eq!(
        replays[0], 0,
        "the re-captured boundary is tessellated afresh, not replayed"
    );
    assert!(replays[1] > 0, "the stable boundary still replays");
    assert_eq!(
        boundary_slots(&renderer, recaptured_id),
        Some(slots_before),
        "the dropped entry returned its GPU slots: the same-sized repopulation reuses them"
    );
}

// ---------- PF-1: retained geometry is valid for one capture only ----------

/// A boundary whose whole body is one 40x40 rect at `x`, in `color`.
fn one_rect_body(x: f32, color: crate::style::Color) -> Vec<Primitive> {
    vec![Primitive::filled_rect(
        crate::layout::Rect::from_xywh(x, 0.0, 40.0, 40.0),
        color,
    )]
}

/// The cache-hit slice of `capture_id` of `boundary_id`, over the first
/// `len` primitives of the stream.
fn hit_of_capture(
    boundary_id: crate::interaction::ElementId,
    capture_id: crate::render::BoundaryCaptureId,
    len: usize,
) -> crate::render::BoundarySlice {
    crate::render::BoundarySlice {
        boundary_id,
        capture_id,
        start: 0,
        end: len,
        cache_hit: true,
        replay_delta: None,
    }
}

/// What a [`DRIFT_VIEWPORT`] frame shows inside the rect of
/// `one_rect_body(0.0, ..)` and inside that of `one_rect_body(100.0, ..)`.
fn body_spots(rgba: &[u8]) -> (Paint, Paint) {
    drift_spots(rgba)
}

/// PF-1 route (a): the frame mailbox is latest-wins, so the frame that
/// re-captured a boundary can be displaced before the renderer takes it.
/// The frame that survives is a cache hit against the displaced one. The
/// renderer retained the geometry of the capture before it, and nothing
/// but the slice's capture id says that this hit is not a hit on that.
#[test]
fn a_hit_of_a_capture_the_renderer_never_saw_draws_the_new_geometry() {
    use crate::render::BoundaryCaptureId;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let id = crate::interaction::ElementId::next_unique();

    // Captured RED at x = 0: populated, then replayed.
    let red = one_rect_body(0.0, Color::RED);
    let first = hit_of_capture(id, BoundaryCaptureId::next(), 1);
    for _ in 0..2 {
        let rgba = render_drift_frame(&fixture, &mut renderer, &red, std::slice::from_ref(&first));
        assert_eq!(body_spots(&rgba), (Paint::Red, Paint::Neither));
    }
    assert!(renderer.boundary_geometry_cache.contains_key(&id));

    // Re-captured BLUE at x = 100, in a frame that never reaches the
    // renderer. The next frame replays that capture.
    let blue = one_rect_body(100.0, Color::BLUE);
    let second = hit_of_capture(id, BoundaryCaptureId::next(), 1);
    let rgba = render_drift_frame(
        &fixture,
        &mut renderer,
        &blue,
        std::slice::from_ref(&second),
    );
    assert_eq!(
        body_spots(&rgba),
        (Paint::Neither, Paint::Blue),
        "the hit names a capture the renderer holds no geometry of"
    );

    // From here on it is an ordinary replay of the new capture.
    let slots = boundary_slots(&renderer, id);
    assert!(slots.is_some(), "the new capture was populated");
    let rgba = render_drift_frame(
        &fixture,
        &mut renderer,
        &blue,
        std::slice::from_ref(&second),
    );
    assert_eq!(body_spots(&rgba), (Paint::Neither, Paint::Blue));
    assert_eq!(boundary_slots(&renderer, id), slots);
    assert_eq!(errors.get(), 0);
}

/// PF-1 route (c), PF-2: the compositor skips a frame whose damage is
/// empty or whose acquire failed, and tells the renderer the frame's
/// slices. A boundary that the skipped frame re-captured inline (inside a
/// blur, a compositing group or another boundary) has no slice in it, so
/// that list cannot retire its geometry. Nor can a later skipped frame
/// that lists the boundary as a cache hit.
#[test]
fn a_boundary_recaptured_inline_in_a_skipped_frame_draws_the_new_geometry() {
    use crate::render::BoundaryCaptureId;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let id = crate::interaction::ElementId::next_unique();

    let red = one_rect_body(0.0, Color::RED);
    let first = hit_of_capture(id, BoundaryCaptureId::next(), 1);
    for _ in 0..2 {
        render_drift_frame(&fixture, &mut renderer, &red, std::slice::from_ref(&first));
    }
    assert!(renderer.boundary_geometry_cache.contains_key(&id));

    // Skipped frame 1 re-captures the boundary inline: no slice names it.
    // Skipped frame 2 records its slice again, as a hit of that capture.
    let second = hit_of_capture(id, BoundaryCaptureId::next(), 1);
    renderer.note_skipped_frame(&[]);
    renderer.note_skipped_frame(std::slice::from_ref(&second));

    let blue = one_rect_body(100.0, Color::BLUE);
    let rgba = render_drift_frame(
        &fixture,
        &mut renderer,
        &blue,
        std::slice::from_ref(&second),
    );
    assert_eq!(
        body_spots(&rgba),
        (Paint::Neither, Paint::Blue),
        "two skipped frames hid the re-capture; the capture id did not"
    );
    assert_eq!(errors.get(), 0);
}

/// A boundary child for the end-to-end tests: one 40x40 red rect at the
/// element's origin.
struct RedSquare(crate::interaction::ElementId, crate::component::DirtyFlags);

impl crate::component::Element for RedSquare {
    fn layout(
        &mut self,
        _: crate::layout::BoxConstraints,
        _: &mut crate::component::LayoutCtx,
    ) -> Size {
        Size::new(40.0, 40.0)
    }

    fn render(&self, ctx: &mut crate::render::RenderContext, _: Size) {
        ctx.fill_rect(
            crate::layout::Rect::from_xywh(0.0, 0.0, 40.0, 40.0),
            crate::style::Color::RED,
        );
    }

    fn element_id(&self) -> crate::interaction::ElementId {
        self.0
    }

    fn dirty_flags(&self) -> crate::component::DirtyFlags {
        self.1
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::DirtyFlags> {
        Some(&mut self.1)
    }
}

/// A `RepaintBoundary` element around a [`RedSquare`].
fn red_square_boundary() -> crate::composites::RepaintBoundaryElement {
    crate::composites::RepaintBoundaryElement::for_test(crate::component::ElementNode::new(
        RedSquare(
            crate::interaction::ElementId::new(),
            crate::component::DirtyFlags::default(),
        ),
    ))
}

/// Render what `ctx` recorded as one [`DRIFT_VIEWPORT`] frame.
fn render_recorded_frame(
    fixture: &test_gpu_fixture::TestGpuFixture,
    renderer: &mut UnifiedRenderer,
    ctx: &crate::render::RenderContext,
) -> Vec<u8> {
    render_drift_frame(fixture, renderer, ctx.primitives(), ctx.boundary_slices())
}

/// PF-1 route (b), end to end through the recorder (Codex R5-3). A
/// `RepaintBoundary` rendered inside a blur records no slice (audit
/// C-066), so when it moves there it re-captures with no frame carrying a
/// `cache_hit = false` slice. Once the blur is gone the boundary is a
/// cache hit with no delta, at its new position. If the blurred frame was
/// displaced in the mailbox, the renderer still holds the geometry it
/// retained before the move.
#[test]
fn a_boundary_recaptured_inside_a_blur_is_drawn_where_it_moved_to() {
    use crate::component::Element;
    use crate::layout::Transform2D;
    use crate::render::RenderContext;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let boundary = red_square_boundary();
    let size = Size::new(40.0, 40.0);
    let moved = Transform2D::translate(DRIFT_X, 0.0);

    // At rest at the root: the capture, then the hit that populates.
    for frame in 0..2 {
        let mut ctx = RenderContext::new();
        boundary.render(&mut ctx, size);
        assert_eq!(ctx.boundary_slices()[0].cache_hit, frame == 1);
        let rgba = render_recorded_frame(&fixture, &mut renderer, &ctx);
        assert_eq!(
            body_spots(&rgba),
            (Paint::Red, Paint::Neither),
            "frame {frame}"
        );
    }
    assert_eq!(renderer.boundary_geometry_cache.len(), 1);

    // Moved and blurred: recorded, and displaced before the renderer
    // takes it.
    let mut displaced = RenderContext::new();
    displaced.with_blur(4.0, |scope| {
        scope.with_transform(moved, |inner| boundary.render(inner, size));
    });
    assert!(displaced.boundary_slices().is_empty());

    // Moved, no longer blurred: the renderer's next frame.
    for frame in 0..2 {
        let mut ctx = RenderContext::new();
        ctx.with_transform(moved, |inner| boundary.render(inner, size));
        let slice = ctx.boundary_slices()[0];
        assert!(slice.cache_hit && slice.replay_delta.is_none());
        let rgba = render_recorded_frame(&fixture, &mut renderer, &ctx);
        assert_eq!(
            body_spots(&rgba),
            (Paint::Neither, Paint::Red),
            "frame {frame} after the move"
        );
    }
    assert_eq!(errors.get(), 0);
}

/// A boundary child whose rect carries a transform of its own: a 10x10
/// red rect at (0, 10), drawn under a translate of 30 px to the right.
struct OffsetSquare(crate::interaction::ElementId, crate::component::DirtyFlags);

impl crate::component::Element for OffsetSquare {
    fn layout(
        &mut self,
        _: crate::layout::BoxConstraints,
        _: &mut crate::component::LayoutCtx,
    ) -> Size {
        Size::new(40.0, 20.0)
    }

    fn render(&self, ctx: &mut crate::render::RenderContext, _: Size) {
        ctx.with_transform(crate::layout::Transform2D::translate(30.0, 0.0), |inner| {
            inner.fill_rect(
                crate::layout::Rect::from_xywh(0.0, 10.0, 10.0, 10.0),
                crate::style::Color::RED,
            );
        });
    }

    fn element_id(&self) -> crate::interaction::ElementId {
        self.0
    }

    fn dirty_flags(&self) -> crate::component::DirtyFlags {
        self.1
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::DirtyFlags> {
        Some(&mut self.1)
    }
}

/// PF-1 route (d), end to end through the recorder: a `RepaintBoundary`
/// under an animated scale is drawn at the current scale on every frame,
/// whether the renderer retains its geometry (an unbounded population
/// budget) or draws it uncached (no budget).
///
/// The boundary's rect carries a translate of its own, so the ancestor
/// scale has to be applied on the world side of it: 2 x (30 + x), not
/// 30 + 2 x.
#[test]
fn a_boundary_under_an_animated_scale_is_drawn_at_the_current_scale() {
    use crate::component::Element;
    use crate::layout::Transform2D;
    use crate::render::RenderContext;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    /// One frame of the animation: the ancestor scale, a pixel inside the
    /// rect at that scale, and pixels where a rect left at another scale,
    /// or scaled on the wrong side of its own translate, would show.
    struct ScaledFrame {
        scale: f32,
        inside: (u32, u32),
        outside: &'static [(u32, u32)],
    }
    // The rect covers x 30..40, y 10..20 at scale 1.
    let at_1 = || ScaledFrame {
        scale: 1.0,
        inside: (35, 15),
        outside: &[(70, 30), (105, 45)],
    };
    let at_2 = || ScaledFrame {
        scale: 2.0,
        inside: (70, 30),
        outside: &[(35, 15), (40, 30), (105, 45)],
    };
    let at_3 = || ScaledFrame {
        scale: 3.0,
        inside: (105, 45),
        outside: &[(35, 15), (70, 30), (45, 45)],
    };
    let frames = [at_1(), at_1(), at_2(), at_2(), at_3()];
    let width = DRIFT_VIEWPORT.0;
    for (label, budget) in [
        ("retained", std::time::Duration::MAX),
        ("uncached", std::time::Duration::ZERO),
    ] {
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(budget);
        let boundary = crate::composites::RepaintBoundaryElement::for_test(
            crate::component::ElementNode::new(OffsetSquare(
                crate::interaction::ElementId::new(),
                crate::component::DirtyFlags::default(),
            )),
        );
        for (frame, expected) in frames.iter().enumerate() {
            let ScaledFrame {
                scale,
                inside,
                outside,
            } = *expected;
            let mut ctx = RenderContext::new();
            ctx.with_transform(Transform2D::scale(scale, scale), |inner| {
                boundary.render(inner, Size::new(40.0, 20.0));
            });
            let rgba = render_recorded_frame(&fixture, &mut renderer, &ctx);
            assert_eq!(
                paint_at(&rgba, width, inside.0, inside.1),
                Paint::Red,
                "{label}, frame {frame}: the rect at scale {scale}"
            );
            for spot in outside {
                assert_eq!(
                    paint_at(&rgba, width, spot.0, spot.1),
                    Paint::Neither,
                    "{label}, frame {frame}: nothing at {spot:?} at scale {scale}"
                );
            }
        }
        assert_eq!(errors.get(), 0);
    }
}

/// Run one cache-hit `slice` through the boundary path at a 200x100
/// viewport, as a frame of its own ([`submit_queued_copies`]). Returns how
/// many batches it tessellated afresh (`DrawBatch::Geometry`: a population)
/// and how many it replayed from retained geometry
/// (`DrawBatch::BoundaryGeometry`).
fn populated_and_replayed_batches(
    renderer: &mut UnifiedRenderer,
    frame: u64,
    primitives: &[Primitive],
    slice: &crate::render::BoundarySlice,
) -> (usize, usize) {
    let viewport = Size::new(200.0, 100.0);
    let scale_factor = 1.0;
    let cache_version =
        boundary_cache::CacheVersion::new(viewport, scale_factor, renderer.atlas.generation());
    let white_uv = renderer.atlas.white_uv();
    renderer.frame_counter = frame;
    let mut batches = Vec::new();
    let handled = renderer.try_handle_boundary_slice(
        slice,
        primitives,
        white_uv,
        scale_factor,
        UnifiedVertex::NO_CLIP,
        viewport,
        &mut Vec::new(),
        &mut Vec::new(),
        &mut Vec::new(),
        &mut Vec::new(),
        &mut Vec::new(),
        &mut batches,
        cache_version,
    );
    assert!(handled, "a cache-hit rect slice is cacheable");
    submit_queued_copies(renderer);
    let count = |wanted: fn(&DrawBatch) -> bool| batches.iter().filter(|b| wanted(b)).count();
    (
        count(|batch| matches!(batch, DrawBatch::Geometry { .. })),
        count(|batch| matches!(batch, DrawBatch::BoundaryGeometry { .. })),
    )
}

/// PF-1, the fast path: a hit of the capture the renderer retained is a
/// replay, however many frames it lasts. Only a hit of another capture
/// populates again, once.
#[test]
fn a_hit_of_the_retained_capture_replays_without_repopulating() {
    use crate::render::BoundaryCaptureId;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, _errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let id = crate::interaction::ElementId::next_unique();
    let body = one_rect_body(0.0, Color::RED);

    let mut populations = 0;
    let mut frame = 0;
    for capture in 0..3 {
        let slice = hit_of_capture(id, BoundaryCaptureId::next(), 1);
        let mut slots = None;
        for hit in 0..8 {
            frame += 1;
            let (populated, replayed) =
                populated_and_replayed_batches(&mut renderer, frame, &body, &slice);
            populations += usize::from(populated > 0);
            if hit == 0 {
                assert_eq!(
                    (populated, replayed),
                    (1, 0),
                    "capture {capture}: its first hit populates"
                );
                slots = boundary_slots(&renderer, id);
                assert!(slots.is_some());
            } else {
                assert_eq!(
                    (populated, replayed),
                    (0, 1),
                    "capture {capture}, hit {hit}: a replay"
                );
                assert_eq!(boundary_slots(&renderer, id), slots);
            }
        }
    }
    assert_eq!(populations, 3, "one population per capture over 24 frames");
}

/// PF-1: a stale entry is never replayed, also when the frame has no
/// budget to populate the new capture. The slice is drawn uncached from
/// its own primitives, and the entry's GPU slots are returned.
#[test]
fn a_stale_capture_is_not_replayed_while_its_repopulation_is_deferred() {
    use crate::render::BoundaryCaptureId;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let id = crate::interaction::ElementId::next_unique();

    let red = one_rect_body(0.0, Color::RED);
    let first = hit_of_capture(id, BoundaryCaptureId::next(), 1);
    render_drift_frame(&fixture, &mut renderer, &red, std::slice::from_ref(&first));
    assert!(renderer.boundary_geometry_cache.contains_key(&id));

    // No frame has room for a population from here on.
    renderer.set_population_budget(std::time::Duration::ZERO);
    let blue = one_rect_body(100.0, Color::BLUE);
    let second = hit_of_capture(id, BoundaryCaptureId::next(), 1);
    for frame in 0..2 {
        let rgba = render_drift_frame(
            &fixture,
            &mut renderer,
            &blue,
            std::slice::from_ref(&second),
        );
        assert_eq!(
            body_spots(&rgba),
            (Paint::Neither, Paint::Blue),
            "frame {frame}: drawn uncached from the new capture"
        );
        assert!(
            !renderer.boundary_geometry_cache.contains_key(&id),
            "frame {frame}: the stale entry is gone and nothing replaced it"
        );
    }
    assert_eq!(errors.get(), 0);
}

/// PF-1, the raster-promotion path: a promoted boundary is composited from
/// a texture of its retained geometry. That texture is as stale as the
/// geometry once the boundary is captured again, so a hit of another
/// capture must neither composite it nor keep it.
#[test]
fn a_promoted_boundary_does_not_composite_another_captures_snapshot() {
    use crate::render::BoundaryCaptureId;
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let id = crate::interaction::ElementId::next_unique();

    // Populate, then hit until the capture pass has promoted the boundary,
    // then one more frame, which composites the snapshot.
    let red = one_rect_body(0.0, Color::RED);
    let first = hit_of_capture(id, BoundaryCaptureId::next(), 1);
    for _ in 0..=u64::from(PROMOTION_THRESHOLD) + 1 {
        let rgba = render_drift_frame(&fixture, &mut renderer, &red, std::slice::from_ref(&first));
        assert_eq!(body_spots(&rgba), (Paint::Red, Paint::Neither));
    }
    assert!(
        renderer.boundary_raster_cache.contains(id),
        "the boundary was promoted: without a snapshot the test is vacuous"
    );

    let blue = one_rect_body(100.0, Color::BLUE);
    let second = hit_of_capture(id, BoundaryCaptureId::next(), 1);
    let rgba = render_drift_frame(
        &fixture,
        &mut renderer,
        &blue,
        std::slice::from_ref(&second),
    );
    assert_eq!(
        body_spots(&rgba),
        (Paint::Neither, Paint::Blue),
        "the snapshot shows the capture before this one"
    );
    assert!(
        !renderer.boundary_raster_cache.contains(id),
        "the stale snapshot was dropped with the geometry it was made from"
    );
    let entry = &renderer.boundary_geometry_cache[&id];
    assert!(!entry.raster_promoted);
    assert_eq!(entry.consecutive_cache_hits, 0, "promotion starts over");
    assert_eq!(errors.get(), 0);
}

/// PF-1: a raster capture job copies the segments of the capture that
/// reached the promotion threshold. A job still pending when the boundary
/// is captured again must not snapshot those segments under the new
/// capture's entry: their GPU slots are free by then.
#[test]
fn a_raster_capture_job_of_another_capture_is_dropped() {
    use crate::render::BoundaryCaptureId;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let id = crate::interaction::ElementId::next_unique();
    let body = one_rect_body(0.0, Color::RED);
    let slice = hit_of_capture(id, BoundaryCaptureId::next(), 1);
    render_drift_frame(&fixture, &mut renderer, &body, std::slice::from_ref(&slice));

    // A job left over from the capture before this one.
    let entry = &renderer.boundary_geometry_cache[&id];
    let stale_job = boundary_raster_cache::RasterCaptureJob {
        boundary_id: id,
        capture_id: BoundaryCaptureId::next(),
        segments: entry.segments.clone(),
        capture_bounds: entry.paint_bounds.expect("a rect has paint bounds"),
        scale_factor: 1.0,
    };
    renderer
        .scratch_boundary_raster_capture_jobs
        .push(stale_job);

    let rgba = render_drift_frame(&fixture, &mut renderer, &body, std::slice::from_ref(&slice));
    assert_eq!(body_spots(&rgba), (Paint::Red, Paint::Neither));
    assert!(
        !renderer.boundary_raster_cache.contains(id),
        "no snapshot was made from another capture's segments"
    );
    assert!(!renderer.boundary_geometry_cache[&id].raster_promoted);
    assert!(renderer.scratch_boundary_raster_capture_jobs.is_empty());
    assert_eq!(errors.get(), 0);
}

/// MR-07 (V1-D18): a first cache-hit frame whose population would overrun
/// the frame budget draws the slice uncached and leaves the cache empty.
/// The first later frame with slack populates it.
#[test]
fn over_budget_boundary_population_renders_uncached_then_populates_later() {
    use std::time::{Duration, Instant};

    use crate::interaction::ElementId;
    use crate::render::BoundarySlice;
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
        crate::graphics::GpuErrorCount::default(),
    );
    let primitives = vec![Primitive::filled_rect(
        crate::layout::Rect::from_xywh(0.0, 0.0, 80.0, 40.0),
        Color::RED,
    )];
    let boundary_id = ElementId::next_unique();
    let slice = BoundarySlice {
        boundary_id,
        capture_id: crate::render::BoundaryCaptureId::next(),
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

    // `at` is when the frame's budget began to run. `None` leaves the gate's
    // clock stopped: the frame has spent nothing when it reaches the slice,
    // however long this thread was descheduled on the way (PF-16). Returns
    // the batches the call drew the slice with.
    let run_frame = |renderer: &mut UnifiedRenderer, frame: u64, at: Option<Instant>| -> usize {
        renderer.frame_counter = frame;
        if let Some(at) = at {
            renderer.population_gate.begin_frame(|| at);
        }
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
        renderer.population_gate.end_frame();
        submit_queued_copies(renderer);
        assert!(
            handled,
            "frame {frame}: a cache-hit rect slice is drawn here"
        );
        batches
            .iter()
            .filter(|batch| matches!(batch, DrawBatch::Geometry { .. }))
            .count()
    };

    // Frame 1 has already spent more than its 2 ms budget. Load can only
    // make it later still.
    let spent = Instant::now()
        .checked_sub(Duration::from_millis(5))
        .expect("the monotonic clock is past 5 ms");
    assert_eq!(
        run_frame(&mut renderer, 1, Some(spent)),
        1,
        "over budget: the slice is drawn uncached, from its own primitives"
    );
    assert!(
        !renderer.boundary_geometry_cache.contains_key(&boundary_id),
        "nothing was populated on the over-budget frame"
    );

    // Frame 2 has spent nothing, so the population fits. A frame timed on
    // the wall clock here had to reach the slice within 2 ms of its start,
    // and a descheduled test thread failed it.
    assert_eq!(run_frame(&mut renderer, 2, None), 1);
    assert!(
        renderer.boundary_geometry_cache.contains_key(&boundary_id),
        "the first frame with slack populates the cache"
    );
}

/// A cache-hit boundary of one rect: its stream and its slice.
fn rect_boundary() -> (Vec<Primitive>, crate::render::BoundarySlice) {
    let primitives = vec![Primitive::filled_rect(
        crate::layout::Rect::from_xywh(0.0, 0.0, 80.0, 40.0),
        crate::style::Color::RED,
    )];
    let slice = crate::render::BoundarySlice {
        boundary_id: crate::interaction::ElementId::next_unique(),
        capture_id: crate::render::BoundaryCaptureId::next(),
        start: 0,
        end: 1,
        cache_hit: true,
        replay_delta: None,
    };
    (primitives, slice)
}

/// Offer `slice` to the boundary path outside a frame: the gate's clock is
/// stopped, so the frame has spent nothing. Returns whether the path handled
/// the slice; `false` leaves it to the uncached tessellator.
fn offer_boundary_outside_a_frame(
    renderer: &mut UnifiedRenderer,
    slice: &crate::render::BoundarySlice,
    primitives: &[Primitive],
    viewport: Size,
) -> bool {
    offer_boundary(renderer, slice, primitives, viewport)
}

/// Offer `slice` to the boundary path, in whatever frame the gate is in.
/// Returns whether the path handled the slice; `false` leaves it to the
/// uncached tessellator. A population it made can be replayed by the next
/// offer ([`submit_queued_copies`]).
fn offer_boundary(
    renderer: &mut UnifiedRenderer,
    slice: &crate::render::BoundarySlice,
    primitives: &[Primitive],
    viewport: Size,
) -> bool {
    let handled = offer_boundary_to_a_frame_left_open(renderer, slice, primitives, viewport);
    submit_queued_copies(renderer);
    handled
}

/// [`offer_boundary`] without the end of the frame: the copies of a
/// population it made stay queued, as in a frame whose encoder is still to
/// come, or never does.
fn offer_boundary_to_a_frame_left_open(
    renderer: &mut UnifiedRenderer,
    slice: &crate::render::BoundarySlice,
    primitives: &[Primitive],
    viewport: Size,
) -> bool {
    let scale_factor = 1.0;
    let cache_version =
        boundary_cache::CacheVersion::new(viewport, scale_factor, renderer.atlas.generation());
    let white_uv = renderer.atlas.white_uv();
    renderer.try_handle_boundary_slice(
        slice,
        primitives,
        white_uv,
        scale_factor,
        UnifiedVertex::NO_CLIP,
        viewport,
        &mut Vec::new(),
        &mut Vec::new(),
        &mut Vec::new(),
        &mut Vec::new(),
        &mut Vec::new(),
        &mut Vec::new(),
        cache_version,
    )
}

/// A cache-hit slice over all of `primitives`, of a boundary of its own.
fn hit_slice_over(primitives: &[Primitive]) -> crate::render::BoundarySlice {
    crate::render::BoundarySlice {
        boundary_id: crate::interaction::ElementId::next_unique(),
        capture_id: crate::render::BoundaryCaptureId::next(),
        start: 0,
        end: primitives.len(),
        cache_hit: true,
        replay_delta: None,
    }
}

/// The viewport of the heavy chart scene.
const CHART_VIEWPORT: Size = Size::new(1200.0, 800.0);

/// The first `count` primitives of the `chart_grid_stress` draw routine of
/// kui-perf-harness, the content of its `animated_boundary_heavy` scene: 96
/// charts of 7 dashed gridlines, 16 wicks, 16 candle bodies and one
/// 16-point path, 3,840 primitives in all. The wicks and the bodies
/// alternate between two pipelines, so nearly every primitive is a segment
/// of its own.
fn heavy_chart_scene_body(count: usize) -> Vec<Primitive> {
    use crate::layout::{Point, Rect};
    use crate::render::primitives::{LinePrimitive, PathCommand, PathPrimitive};
    use crate::style::{Color, DashPattern, Stroke};

    let (cols, rows) = (12, 8);
    let (cell_w, cell_h) = (
        CHART_VIEWPORT.width / cols as f32,
        CHART_VIEWPORT.height / rows as f32,
    );
    let mut out = Vec::with_capacity(3_840);
    for row in 0..rows {
        for col in 0..cols {
            let (x, y) = (col as f32 * cell_w, row as f32 * cell_h);
            let phase = (row * cols + col) as f32 * 0.05;
            let pad = 6.0;
            let (ix, iy) = (x + pad, y + pad);
            let (iw, ih) = (cell_w - 2.0 * pad, cell_h - 2.0 * pad);
            let grid = Stroke::new(Color::rgba(255, 255, 255, 24), 1.0);
            for i in 1..8 {
                let gy = iy + ih * (i as f32 / 8.0);
                out.push(Primitive::Line(LinePrimitive::dashed(
                    Point::new(ix, gy),
                    Point::new(ix + iw, gy),
                    grid,
                    DashPattern::new(4.0, 4.0),
                )));
            }
            let wick = Stroke::new(Color::rgb(0xb4, 0xbe, 0xfe), 1.0);
            let outer = iw / 16.0;
            let body_w = outer * 0.6;
            let mut points = Vec::with_capacity(16);
            for i in 0..16 {
                let cx = ix + (i as f32 + 0.5) * outer;
                let t = phase + i as f32 * 0.3;
                let mid = iy + ih * 0.5;
                let high = mid - ih * 0.30 + t.sin() * ih * 0.10;
                let low = mid + ih * 0.30 + t.cos() * ih * 0.10;
                let open = mid + (t * 1.5).cos() * ih * 0.18;
                let close = mid + (t * 2.0).sin() * ih * 0.18;
                out.push(Primitive::Line(LinePrimitive::new(
                    Point::new(cx, high),
                    Point::new(cx, low),
                    wick,
                )));
                let (top, bottom) = (open.min(close), open.max(close));
                out.push(Primitive::filled_rect(
                    Rect::from_xywh(cx - body_w * 0.5, top, body_w, (bottom - top).max(1.0)),
                    Color::rgb(0xa6, 0xe3, 0xa1),
                ));
                points.push(Point::new(cx, mid + (t * 1.5).sin() * ih * 0.15));
            }
            let mut commands = vec![PathCommand::MoveTo(points[0])];
            commands.extend(points[1..].iter().map(|p| PathCommand::LineTo(*p)));
            out.push(Primitive::Path(
                PathPrimitive::new(commands).stroke(Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.5)),
            ));
        }
    }
    assert_eq!(out.len(), 3_840);
    out.truncate(count);
    out
}

/// What the retained entry of `id` holds: its segments, and the vertex and
/// index bytes in its blocks.
fn retained_upload(
    renderer: &UnifiedRenderer,
    id: crate::interaction::ElementId,
) -> (usize, usize) {
    let entry = &renderer.boundary_geometry_cache[&id];
    let vertex_bytes: usize = entry.blocks.vertex.iter().map(|block| block.len()).sum();
    (
        entry.segments.len(),
        vertex_bytes + entry.blocks.index.len(),
    )
}

/// The render-stage budgets r(T) of ADR-047 rule R1 at the two refresh rates
/// the population tests run at: 2 ms at 120 Hz and 0.73 ms at 240 Hz.
fn render_budgets() -> [(&'static str, std::time::Duration); 2] {
    let at = |period_ns| {
        kui_frame::StageBudgets::for_period(
            std::time::Duration::from_nanos(period_ns),
            kui_frame::LATCH_RESERVE,
        )
        .render
    };
    [("120 Hz", at(8_333_333)), ("240 Hz", at(4_166_666))]
}

/// Rates so high, a quarter of an hour for a population and for each further
/// segment of it, that whatever a population is measured at lowers each rate
/// it samples by the full step, one eighth.
const A_QUARTER_OF_AN_HOUR: population_gate::UploadCost = population_gate::UploadCost {
    fixed_ns: 1e12,
    segment_ns: 1e12,
};

/// A gate of `budget` that the next sample teaches: at
/// [`A_QUARTER_OF_AN_HOUR`], past the populations a gate learns nothing
/// from, and with one sample far below its rates taken already, since a rate
/// follows the median of its last three.
fn a_gate_the_next_sample_teaches(budget: std::time::Duration) -> population_gate::PopulationGate {
    use population_gate::{PopulationGate, Upload};

    let mut gate = PopulationGate::new(budget, A_QUARTER_OF_AN_HOUR).warmed();
    let two_segments = Upload {
        segments: 2,
        bytes: 0,
    };
    gate.record(two_segments, std::time::Duration::ZERO);
    assert_eq!(
        gate.cost(),
        A_QUARTER_OF_AN_HOUR,
        "one sample alone moves no rate"
    );
    gate
}

/// PF-12: 4,000 rects are one retained segment, and a population costs by
/// its segments. A seed that costed it by its primitives put them at 16 ms,
/// so nothing over 500 primitives was populated at 120 Hz (250 at 240 Hz): a
/// large static boundary was tessellated again on every frame.
#[test]
fn four_thousand_rects_populate_at_both_refresh_rates() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    for (rate, budget) in render_budgets() {
        // A renderer as a window gets it: the seed cost model.
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.begin_render_stage(budget, None);
        let (primitives, slice) =
            drifting_rects_boundary(crate::interaction::ElementId::next_unique(), 4_000, None);
        assert!(offer_boundary_outside_a_frame(
            &mut renderer,
            &slice,
            &primitives,
            Size::new(200.0, 100.0)
        ));
        assert!(
            renderer
                .boundary_geometry_cache
                .contains_key(&slice.boundary_id),
            "{rate}: 4,000 rects fit the {budget:?} budget"
        );
        assert_eq!(retained_upload(&renderer, slice.boundary_id).0, 1);
        assert_eq!(errors.get(), 0);
    }
}

/// What the frame that draws the heavy chart scene uncached had spent when
/// it was done, as measured: 0.63 ms, more than it has spent when the
/// scene's slice is gated.
const THE_HEAVY_CHART_SCENE_DRAWN: std::time::Duration = std::time::Duration::from_micros(630);

/// The 3,840 primitives of the `animated_boundary_heavy` scene retain more
/// than 3,000 segments in four blocks, and listing them costs the frame
/// microseconds. The frame that first offers the scene retains it, at 120 Hz
/// and at 240 Hz, although it is the frame that tessellated it too.
///
/// The gate's clock is held still, and the tessellation moves it on by what
/// the test says it took. A frame that has all but the population's estimate
/// behind it still retains the scene, and one a nanosecond further on leaves
/// it uncached.
#[test]
fn the_heavy_chart_scene_populates_at_both_refresh_rates() {
    use std::time::{Duration, Instant};

    use population_gate::{Upload, Work};

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let primitives = heavy_chart_scene_body(3_840);
    let frame_started = Instant::now() + Duration::from_hours(1);
    for (rate, budget) in render_budgets() {
        // A renderer as a window gets it: the seed cost model.
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(budget);
        // Offer a boundary of the scene to a frame that takes `tessellation`
        // over it: what the boundary retains, if it was populated.
        let retained_after = |renderer: &mut UnifiedRenderer, tessellation: Duration| {
            let slice = hit_slice_over(&primitives);
            renderer
                .population_gate
                .stop_clock(frame_started, &[(Work::Tessellation, tessellation)]);
            renderer.population_gate.begin_frame(|| frame_started);
            assert!(
                offer_boundary(renderer, &slice, &primitives, CHART_VIEWPORT),
                "{rate}: the call drew the slice"
            );
            renderer.population_gate.end_frame();
            renderer
                .boundary_geometry_cache
                .contains_key(&slice.boundary_id)
                .then(|| retained_upload(renderer, slice.boundary_id))
        };

        let Some((segments, bytes)) = retained_after(&mut renderer, THE_HEAVY_CHART_SCENE_DRAWN)
        else {
            panic!("{rate}: the scene fits {budget:?} in the frame that tessellates it");
        };
        assert!(
            segments > 3_000,
            "{rate}: the scene retains {segments} segments"
        );

        let estimate = renderer
            .population_gate
            .estimate(Upload { segments, bytes });
        assert!(
            retained_after(&mut renderer, budget - estimate).is_some(),
            "{rate}: the estimate of {estimate:?} is what the frame had left"
        );
        assert!(
            retained_after(&mut renderer, budget - estimate + Duration::from_nanos(1)).is_none(),
            "{rate}: the frame had a nanosecond less than the estimate of {estimate:?} left"
        );
        assert_eq!(errors.get(), 0);
    }
}

/// The heavy chart scene from its first frame to its replay, at the 120 Hz
/// budget and on the gate's stopped clock: every frame that tessellates the
/// scene takes 0.63 ms over it.
///
/// - The first frame reaches the renderer with its render stage's budget
///   spent, and the second with a nanosecond less left than the population
///   is estimated at. Each draws the scene uncached and populates nothing: a
///   population is not admitted into a frame it does not fit.
/// - The third frame has its whole budget, and retains the scene.
/// - Every frame after it replays what was retained: it tessellates nothing
///   (the frame's four vertex vectors and its indices stay empty), populates
///   nothing, and draws each of the 3,168 segments from the blocks.
#[test]
fn the_heavy_chart_scene_is_retained_by_the_first_frame_it_fits_and_replayed_after() {
    use std::time::{Duration, Instant};

    use population_gate::{Upload, Work};

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    // A renderer as a window gets it: the seed cost model.
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let (texture, view) = scissor_test_target(&fixture, 1200, 800);
    let primitives = heavy_chart_scene_body(3_840);
    let slice = hit_slice_over(&primitives);
    let (_, budget) = render_budgets()[0];
    // What the scene retains (`the_heavy_chart_scene_populates_at_both_refresh_rates`).
    let scene = Upload {
        segments: 3_168,
        bytes: 3_643_392,
    };
    let estimate = renderer.population_gate.estimate(scene);
    let room = budget
        .checked_sub(THE_HEAVY_CHART_SCENE_DRAWN + estimate)
        .expect("the population fits the frame that tessellates the scene");
    // What each frame's render stage had spent before the renderer began.
    let spent_before = [
        budget,
        room + Duration::from_nanos(1),
        Duration::ZERO,
        Duration::ZERO,
        Duration::ZERO,
    ];
    let first_frame = Instant::now() + Duration::from_hours(1);

    for (frame, spent) in (1..).zip(spent_before) {
        let encode_started = first_frame + Duration::from_secs(frame);
        renderer.population_gate.stop_clock(
            encode_started,
            &[(Work::Tessellation, THE_HEAVY_CHART_SCENE_DRAWN)],
        );
        renderer.begin_render_stage(budget, Some(encode_started - spent));
        render_scissor_test_frame(
            &fixture,
            &mut renderer,
            &texture,
            &view,
            &primitives,
            std::slice::from_ref(&slice),
            CHART_VIEWPORT,
        );
        let tessellated = !(renderer.scratch_vertices.is_empty()
            && renderer.scratch_rounded_rect_vertices.is_empty()
            && renderer.scratch_line_aa_vertices.is_empty()
            && renderer.scratch_path_aa_vertices.is_empty());
        let retained = renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id);
        match frame {
            1 | 2 => {
                assert!(tessellated, "frame {frame}: the scene is drawn uncached");
                assert_eq!(
                    (retained, renderer.boundary_populations),
                    (false, 0),
                    "frame {frame}: {spent:?} of {budget:?} were spent, and the population \
                     does not fit the rest"
                );
            }
            3 => {
                assert!(
                    tessellated,
                    "frame 3: the frame that populates draws the scene"
                );
                assert_eq!(
                    (retained, renderer.boundary_populations),
                    (true, 1),
                    "frame 3: the first frame the population fits retains the scene"
                );
                assert_eq!(
                    retained_upload(&renderer, slice.boundary_id),
                    (scene.segments, scene.bytes)
                );
            }
            _ => {
                assert!(
                    !tessellated && renderer.scratch_indices.is_empty(),
                    "frame {frame}: a replay tessellates nothing"
                );
                assert_eq!(
                    (retained, renderer.boundary_populations),
                    (true, 1),
                    "frame {frame}: the scene is replayed, not populated again"
                );
                let from_the_blocks = renderer
                    .scratch_batches
                    .iter()
                    .filter(|batch| matches!(batch, DrawBatch::BoundaryGeometry { .. }))
                    .count();
                assert_eq!(
                    (from_the_blocks, renderer.scratch_batches.len()),
                    (scene.segments, scene.segments),
                    "frame {frame}: every retained segment is drawn from its blocks, and \
                     nothing else is drawn"
                );
            }
        }
    }
    assert_eq!(errors.get(), 0);
}

/// PF-12: the gate is asked about exactly what the population retains, the
/// segments and the bytes its tessellation produced. A cost model with only
/// the segment rate set makes the estimate that count, so a budget one
/// nanosecond short of it defers and the budget itself admits. The bytes are
/// no part of the estimate, and the gate is handed their count all the same:
/// it is the count of what the entry's blocks hold.
#[test]
fn a_population_is_gated_on_exactly_the_segments_it_retains() {
    use std::time::Duration;

    use population_gate::{PopulationGate, Upload, UploadCost};

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let free = UploadCost {
        fixed_ns: 0.0,
        segment_ns: 0.0,
    };
    // 64 primitives of a chart: lines, rects and a path, in runs.
    let primitives = heavy_chart_scene_body(64);

    // What a population of them retains.
    renderer.population_gate = PopulationGate::new(Duration::MAX, free);
    let probe = hit_slice_over(&primitives);
    assert!(offer_boundary_outside_a_frame(
        &mut renderer,
        &probe,
        &primitives,
        CHART_VIEWPORT
    ));
    let (segments, bytes) = retained_upload(&renderer, probe.boundary_id);
    assert!(
        segments > 10 && bytes > 10_000,
        "{segments} segments, {bytes} bytes: enough of both to tell them apart"
    );
    assert_eq!(
        renderer
            .population_gate
            .last_sample()
            .map(|(upload, _took)| upload),
        Some(Upload { segments, bytes }),
        "the gate was told what the entry holds"
    );

    let per_segment = UploadCost {
        segment_ns: 1_000.0,
        ..free
    };
    // The fixed term covers the first segment.
    let estimate = Duration::from_micros(segments as u64 - 1);
    let short = estimate - Duration::from_nanos(1);
    renderer.population_gate = PopulationGate::new(short, per_segment);
    let slice = hit_slice_over(&primitives);
    assert!(offer_boundary_outside_a_frame(
        &mut renderer,
        &slice,
        &primitives,
        CHART_VIEWPORT
    ));
    assert!(
        !renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id),
        "{short:?} is short of the estimate of {estimate:?}"
    );

    renderer.population_gate = PopulationGate::new(estimate, per_segment);
    assert!(offer_boundary_outside_a_frame(
        &mut renderer,
        &slice,
        &primitives,
        CHART_VIEWPORT
    ));
    assert!(
        renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id),
        "the estimate of {estimate:?} fits a budget of exactly that"
    );
    assert_eq!(errors.get(), 0);
}

/// V1-D18: the gate's cost model learns from the populations it admits, and
/// each term of the estimate takes its share of what one took. One rect, or
/// 4,000 of them in one segment, is the fixed term alone; a chart's runs are
/// the fixed term and their further segments. Every rate starts so high that
/// whatever a population is measured at lowers the rates it samples by the
/// full step, one eighth.
///
/// The first population of a gate moves nothing: a rate follows the median
/// of its last three measurements. A replay costs no population, so it
/// teaches nothing.
#[test]
fn an_admitted_population_teaches_each_term_its_share() {
    use std::time::Duration;

    use population_gate::{PopulationGate, UploadCost};

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let before = A_QUARTER_OF_AN_HOUR;
    let the_fixed_term = UploadCost {
        fixed_ns: before.fixed_ns * 0.875,
        ..before
    };
    let both = UploadCost {
        segment_ns: before.segment_ns * 0.875,
        ..the_fixed_term
    };
    let one_rect = rect_boundary().0;
    let rects =
        drifting_rects_boundary(crate::interaction::ElementId::next_unique(), 4_000, None).0;
    let chart = heavy_chart_scene_body(64);
    let cases: [(&str, &[Primitive], UploadCost); 3] = [
        ("one rect", &one_rect, the_fixed_term),
        ("4,000 rects", &rects, the_fixed_term),
        ("a chart's runs", &chart, both),
    ];
    for (what, primitives, after) in cases {
        renderer.population_gate = PopulationGate::new(Duration::MAX, before).warmed();
        // Populate a boundary of its own with `primitives`.
        let populate = |renderer: &mut UnifiedRenderer| {
            let slice = hit_slice_over(primitives);
            assert!(offer_boundary_outside_a_frame(
                renderer,
                &slice,
                primitives,
                CHART_VIEWPORT
            ));
            assert!(
                renderer
                    .boundary_geometry_cache
                    .contains_key(&slice.boundary_id)
            );
            slice
        };
        populate(&mut renderer);
        assert_eq!(
            renderer.population_gate.cost(),
            before,
            "{what}: one population alone moves no rate"
        );
        let slice = populate(&mut renderer);
        assert_eq!(renderer.population_gate.cost(), after, "{what}");

        assert!(
            offer_boundary_outside_a_frame(&mut renderer, &slice, primitives, CHART_VIEWPORT),
            "{what}: the second cache-hit frame replays"
        );
        assert_eq!(
            renderer.population_gate.cost(),
            after,
            "{what}: a replay is not a population"
        );
    }
    assert_eq!(errors.get(), 0);
}

/// PF-12: a deferred population retained nothing, so there is no cost to
/// learn: recording it would teach the gate that a population is free. The
/// slice is still drawn, by the call that deferred it and from the
/// tessellation the population would have retained.
#[test]
fn a_deferred_population_is_drawn_and_teaches_the_gate_nothing() {
    use std::time::Duration;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, _errors) = renderer_with_error_counter(&fixture);
    // Nothing fits a zero budget. The clock is stopped (no frame), so the
    // deferral does not depend on how long the call took.
    renderer.population_gate = a_gate_the_next_sample_teaches(Duration::ZERO);
    let (primitives, slice) = rect_boundary();

    for frame in 1..=2 {
        assert_eq!(
            populated_and_replayed_batches(&mut renderer, frame, &primitives, &slice),
            (1, 0),
            "frame {frame}: drawn from its own primitives"
        );
        assert!(
            !renderer
                .boundary_geometry_cache
                .contains_key(&slice.boundary_id),
            "frame {frame}: nothing was retained"
        );
        assert_eq!(
            renderer.population_gate.cost(),
            A_QUARTER_OF_AN_HOUR,
            "frame {frame}: a deferred population is not a sample"
        );
    }
}

/// PF-12: a slice whose body is empty (a wrapper clip around no content) has
/// nothing to retain and nothing to draw. It is not a population: it used to
/// be admitted, leave an entry with no geometry, and have the whole call
/// recorded as a sample of the cost model.
#[test]
fn an_empty_boundary_body_is_not_a_population() {
    use std::time::Duration;

    use crate::render::primitives::GroupPrimitive;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, _errors) = renderer_with_error_counter(&fixture);
    renderer.population_gate = a_gate_the_next_sample_teaches(Duration::MAX);
    let viewport = Size::new(200.0, 100.0);
    let wrapper = Primitive::Group(
        GroupPrimitive::with_primitives(Vec::new())
            .clip(crate::layout::Rect::from_xywh(0.0, 0.0, 80.0, 40.0)),
    );
    let slice = crate::render::BoundarySlice {
        boundary_id: crate::interaction::ElementId::next_unique(),
        capture_id: crate::render::BoundaryCaptureId::next(),
        start: 0,
        end: 1,
        cache_hit: true,
        replay_delta: None,
    };

    for frame in ["the first cache-hit frame", "the second"] {
        assert!(
            offer_boundary_outside_a_frame(
                &mut renderer,
                &slice,
                std::slice::from_ref(&wrapper),
                viewport
            ),
            "{frame}: there is nothing for the caller to draw"
        );
        assert!(
            !renderer
                .boundary_geometry_cache
                .contains_key(&slice.boundary_id),
            "{frame}: nothing was retained"
        );
        assert_eq!(
            renderer.population_gate.cost(),
            A_QUARTER_OF_AN_HOUR,
            "{frame}: nothing was learned"
        );
    }
}

/// PF-26: a body that tessellates to nothing (here a text run with no
/// content) is a population of no segments. Its entry is kept, so every
/// later hit replays nothing instead of tessellating the body again.
/// Nothing is written to the boundary buffers for it, so it is not a sample
/// of what a population costs: recorded, each such boundary lowered the
/// gate's fixed term by an eighth.
#[test]
fn a_body_that_tessellates_to_nothing_keeps_its_entry_and_teaches_nothing() {
    use std::time::Duration;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.population_gate = a_gate_the_next_sample_teaches(Duration::MAX);
    let primitives = vec![Primitive::text(
        "",
        crate::layout::Point::new(10.0, 10.0),
        crate::style::TextStyle::default(),
    )];
    let slice = hit_slice_over(&primitives);

    for frame in 1..=3 {
        assert_eq!(
            populated_and_replayed_batches(&mut renderer, frame, &primitives, &slice),
            (0, 0),
            "frame {frame}: there is nothing to draw"
        );
        assert_eq!(
            retained_upload(&renderer, slice.boundary_id),
            (0, 0),
            "frame {frame}: the entry is kept, and holds no geometry"
        );
        assert_eq!(
            renderer.boundary_populations, 1,
            "frame {frame}: the first frame retained the entry, and every later hit found it"
        );
        assert_eq!(
            renderer.population_gate.cost(),
            A_QUARTER_OF_AN_HOUR,
            "frame {frame}: an upload of nothing is not a sample"
        );
    }
    assert_eq!(errors.get(), 0);
}

/// V1-D18: a frame that is handed no render stage start runs its budget from
/// its own start, so the time it spent before it reaches a slice counts
/// against the slice's population, and the clock stops when the frame is
/// finalized.
#[test]
fn boundary_population_is_charged_the_time_the_frame_already_spent() {
    use std::time::Duration;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, _errors) = renderer_with_error_counter(&fixture);
    // The budget is exactly the upload's estimate: the population fits only
    // in a frame that has spent nothing.
    renderer.population_gate = population_gate::PopulationGate::new(
        Duration::from_micros(1),
        population_gate::UploadCost {
            fixed_ns: 1_000.0,
            segment_ns: 0.0,
        },
    );
    let (primitives, slice) = rect_boundary();
    let viewport = Size::new(200.0, 100.0);
    let (texture, view) = scissor_test_target(&fixture, 200, 100);

    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &primitives,
        std::slice::from_ref(&slice),
        viewport,
    );
    assert!(
        !renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id),
        "the frame had spent time before it reached the slice, so the population was deferred"
    );

    assert!(
        offer_boundary_outside_a_frame(&mut renderer, &slice, &primitives, viewport),
        "the finalized frame's clock no longer runs"
    );
    assert!(
        renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id)
    );
}

/// A render stage that began a minute ago, and a budget of ten seconds: only
/// the stage start can exhaust this budget, so no machine load decides a
/// test that uses the pair.
fn a_render_stage_long_past_its_budget() -> (std::time::Duration, std::time::Instant) {
    let stage_started = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_mins(1))
        .expect("the monotonic clock is past a minute");
    (std::time::Duration::from_secs(10), stage_started)
}

/// PF-15: r(T) runs from the render stage start the render thread hands
/// over (the end of its selection less the check), not from the renderer's
/// own frame start. Damage diffing, the encoder and the retained frame's
/// preparation come before that start, so a frame that spent its budget on
/// them populates nothing. The start it was handed bounds that frame only.
#[test]
fn a_frame_whose_render_stage_already_spent_the_budget_populates_nothing() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, _errors) = renderer_with_error_counter(&fixture);
    let (primitives, slice) = rect_boundary();
    let viewport = Size::new(200.0, 100.0);
    let (texture, view) = scissor_test_target(&fixture, 200, 100);
    let (budget, stage_started) = a_render_stage_long_past_its_budget();

    renderer.begin_render_stage(budget, Some(stage_started));
    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &primitives,
        std::slice::from_ref(&slice),
        viewport,
    );
    assert!(
        !renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id),
        "the render stage began a minute ago: its budget is spent, however late its encode began"
    );

    // The next frame is handed no start, as an offscreen render is: its
    // budget runs from its own start, not from the old instant.
    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &primitives,
        std::slice::from_ref(&slice),
        viewport,
    );
    assert!(
        renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id),
        "a frame with no render stage start runs from its own"
    );
}

/// PF-15: a frame whose acquire fails after the compositor handed its render
/// stage over never reaches the renderer. The start it was handed goes with
/// it, and does not bound the next frame that is rendered.
#[test]
fn a_skipped_frame_takes_its_render_stage_start_with_it() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, _errors) = renderer_with_error_counter(&fixture);
    let (primitives, slice) = rect_boundary();
    let viewport = Size::new(200.0, 100.0);
    let (texture, view) = scissor_test_target(&fixture, 200, 100);
    let (budget, stage_started) = a_render_stage_long_past_its_budget();

    renderer.begin_render_stage(budget, Some(stage_started));
    renderer.note_skipped_frame(&[]);
    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &primitives,
        std::slice::from_ref(&slice),
        viewport,
    );
    assert!(
        renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id),
        "the skipped frame's start is gone: this frame ran from its own"
    );
}

/// V1-D18, native-rate amendment: the renderer bounds a population by the
/// budget it was handed for the frame (the frame's r(T)), not by the 120 Hz
/// default.
#[test]
fn the_renderer_bounds_boundary_population_by_the_budget_it_is_given() {
    use std::time::Duration;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, _errors) = renderer_with_error_counter(&fixture);
    let (primitives, slice) = rect_boundary();
    let viewport = Size::new(200.0, 100.0);
    // One rect is one segment: the seed's fixed term.
    let seed = population_gate::PopulationGate::SEED;
    let fixed = Duration::from_nanos(seed.fixed_ns as u64);
    assert!(fixed < population_gate::PopulationGate::DEFAULT_BUDGET);

    renderer.begin_render_stage(fixed - Duration::from_nanos(1), None);
    assert!(offer_boundary_outside_a_frame(
        &mut renderer,
        &slice,
        &primitives,
        viewport
    ));
    assert!(
        !renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id),
        "the population's estimate does not fit a budget a nanosecond below it"
    );

    renderer.begin_render_stage(fixed, None);
    assert!(offer_boundary_outside_a_frame(
        &mut renderer,
        &slice,
        &primitives,
        viewport
    ));
    assert!(
        renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id)
    );
}

// ---------- A drifting boundary is drawn where it is now ----------

/// The 8-bit RGBA pixels of a render target, row by row without padding.
fn read_target_rgba(
    fixture: &test_gpu_fixture::TestGpuFixture,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let bytes_per_row = (width * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let staging = fixture.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("kui drift test readback"),
        size: u64::from(bytes_per_row) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = fixture
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kui drift test readback encoder"),
        });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    fixture.queue.submit(std::iter::once(encoder.finish()));
    let mapped = staging.slice(..);
    let (sender, receiver) = std::sync::mpsc::channel();
    mapped.map_async(wgpu::MapMode::Read, move |result| {
        let _ = sender.send(result);
    });
    let _ = fixture.device.poll(wgpu::PollType::wait_indefinitely());
    receiver
        .recv()
        .expect("the map callback ran")
        .expect("the readback buffer mapped");
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    {
        let padded = mapped.get_mapped_range().expect("mapped range");
        for row in 0..height as usize {
            let start = row * bytes_per_row as usize;
            rgba.extend_from_slice(&padded[start..start + (width * 4) as usize]);
        }
    }
    staging.unmap();
    rgba
}

/// What a test pixel shows: one of the two test colours, or neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Paint {
    Red,
    Blue,
    Neither,
}

fn paint_at(rgba: &[u8], width: u32, x: u32, y: u32) -> Paint {
    let at = ((y * width + x) * 4) as usize;
    let [red, green, blue, alpha] = [rgba[at], rgba[at + 1], rgba[at + 2], rgba[at + 3]];
    let dominates = |channel: u8, others: [u8; 2]| {
        alpha > 128 && channel > 100 && others.iter().all(|other| channel > other.saturating_mul(2))
    };
    if dominates(red, [green, blue]) {
        Paint::Red
    } else if dominates(blue, [red, green]) {
        Paint::Blue
    } else {
        Paint::Neither
    }
}

const DRIFT_VIEWPORT: (u32, u32) = (200, 100);
/// How far the drifting test boundaries have moved since their capture.
const DRIFT_X: f32 = 100.0;
/// A pixel inside a drifting test boundary's rects at their captured place.
const CAPTURED_SPOT: (u32, u32) = (20, 20);
/// The same pixel after the boundary moved by [`DRIFT_X`].
const CURRENT_SPOT: (u32, u32) = (120, 20);

/// A cache-hit boundary of `count` red rects whose bytes sit at x 0..40 (the
/// place they were captured at), replayed under `delta`.
fn drifting_rects_boundary(
    id: crate::interaction::ElementId,
    count: usize,
    delta: Option<crate::layout::Transform2D>,
) -> (Vec<Primitive>, crate::render::BoundarySlice) {
    let primitives = (0..count)
        .map(|_| {
            Primitive::filled_rect(
                crate::layout::Rect::from_xywh(0.0, 0.0, 40.0, 40.0),
                crate::style::Color::RED,
            )
        })
        .collect::<Vec<_>>();
    let slice = crate::render::BoundarySlice {
        boundary_id: id,
        capture_id: crate::render::BoundaryCaptureId::next(),
        start: 0,
        end: count,
        cache_hit: true,
        replay_delta: delta,
    };
    (primitives, slice)
}

/// `slice` as its producer emits it once the boundary has moved by `delta`
/// since the capture: the same capture, replayed under the delta.
fn drifted(
    slice: crate::render::BoundarySlice,
    delta: crate::layout::Transform2D,
) -> crate::render::BoundarySlice {
    crate::render::BoundarySlice {
        cache_hit: true,
        replay_delta: Some(delta),
        ..slice
    }
}

/// Render one frame of `primitives` with `slices` into a fresh
/// [`DRIFT_VIEWPORT`] target and return its pixels.
fn render_drift_frame(
    fixture: &test_gpu_fixture::TestGpuFixture,
    renderer: &mut UnifiedRenderer,
    primitives: &[Primitive],
    slices: &[crate::render::BoundarySlice],
) -> Vec<u8> {
    let (width, height) = DRIFT_VIEWPORT;
    let (texture, view) = scissor_test_target(fixture, width, height);
    render_scissor_test_frame(
        fixture,
        renderer,
        &texture,
        &view,
        primitives,
        slices,
        Size::new(width as f32, height as f32),
    );
    read_target_rgba(fixture, &texture, width, height)
}

/// What a drifted frame shows at the captured and at the current spot.
fn drift_spots(rgba: &[u8]) -> (Paint, Paint) {
    let width = DRIFT_VIEWPORT.0;
    (
        paint_at(rgba, width, CAPTURED_SPOT.0, CAPTURED_SPOT.1),
        paint_at(rgba, width, CURRENT_SPOT.0, CURRENT_SPOT.1),
    )
}

/// The reference for the tests below: a boundary that was populated while it
/// stood still replays at its current position once it drifts.
#[test]
fn a_populated_drifting_boundary_replays_at_its_current_position() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    for count in [1_usize, 600] {
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(std::time::Duration::MAX);
        let id = crate::interaction::ElementId::next_unique();

        let (primitives, slice) = drifting_rects_boundary(id, count, None);
        render_drift_frame(
            &fixture,
            &mut renderer,
            &primitives,
            std::slice::from_ref(&slice),
        );
        assert!(renderer.boundary_geometry_cache.contains_key(&id));

        let slots = boundary_slots(&renderer, id);

        let slice = drifted(slice, crate::layout::Transform2D::translate(DRIFT_X, 0.0));
        let rgba = render_drift_frame(
            &fixture,
            &mut renderer,
            &primitives,
            std::slice::from_ref(&slice),
        );
        assert_eq!(
            drift_spots(&rgba),
            (Paint::Neither, Paint::Red),
            "{count} rects"
        );
        assert_eq!(
            boundary_slots(&renderer, id),
            slots,
            "{count} rects: the drifted frame replayed the geometry retained at rest"
        );
        assert_eq!(errors.get(), 0);
    }
}

/// V1-D18: a population that does not fit the frame is deferred, and the
/// slice is drawn uncached. Its bytes still sit where the boundary was
/// captured, so the uncached draw must apply the slice's `replay_delta` as
/// the replay does. Without it a drifting boundary whose population is
/// deferred stays frozen at its captured position.
#[test]
fn a_deferred_drifting_boundary_is_drawn_at_its_current_position() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    // Nothing fits a zero budget: the population is deferred on every
    // frame, whatever the gate's cost model says 600 primitives cost.
    renderer.set_population_budget(std::time::Duration::ZERO);
    let count = 600;
    let id = crate::interaction::ElementId::next_unique();

    let (primitives, slice) = drifting_rects_boundary(id, count, None);
    let rgba = render_drift_frame(
        &fixture,
        &mut renderer,
        &primitives,
        std::slice::from_ref(&slice),
    );
    assert_eq!(drift_spots(&rgba), (Paint::Red, Paint::Neither));

    let slice = drifted(slice, crate::layout::Transform2D::translate(DRIFT_X, 0.0));
    let rgba = render_drift_frame(
        &fixture,
        &mut renderer,
        &primitives,
        std::slice::from_ref(&slice),
    );
    assert!(
        !renderer.boundary_geometry_cache.contains_key(&id),
        "the population stayed deferred"
    );
    assert_eq!(drift_spots(&rgba), (Paint::Neither, Paint::Red));
    assert_eq!(errors.get(), 0);
}

/// The frame that populates a boundary draws it from the freshly tessellated
/// bytes, which sit where the boundary was captured. When the boundary has
/// drifted by then (a deferred population lands frames after the capture),
/// that frame must show it at its current position too, and the retained
/// geometry must keep the captured position the later replays offset from.
#[test]
fn a_boundary_populated_while_drifting_is_drawn_at_its_current_position() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    for count in [1_usize, 600] {
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(std::time::Duration::MAX);
        let id = crate::interaction::ElementId::next_unique();
        let delta = crate::layout::Transform2D::translate(DRIFT_X, 0.0);
        let (primitives, slice) = drifting_rects_boundary(id, count, Some(delta));

        let rgba = render_drift_frame(
            &fixture,
            &mut renderer,
            &primitives,
            std::slice::from_ref(&slice),
        );
        assert!(
            renderer.boundary_geometry_cache.contains_key(&id),
            "the first cache-hit frame populated the boundary"
        );
        assert_eq!(
            drift_spots(&rgba),
            (Paint::Neither, Paint::Red),
            "{count} rects, the populating frame"
        );

        let rgba = render_drift_frame(
            &fixture,
            &mut renderer,
            &primitives,
            std::slice::from_ref(&slice),
        );
        assert_eq!(
            drift_spots(&rgba),
            (Paint::Neither, Paint::Red),
            "{count} rects, the replay"
        );
        assert_eq!(errors.get(), 0);
    }
}

/// The uncached draw of a drifted slice binds the slice's offset for every
/// geometry pipeline: sharp rects, rounded rects, lines and paths each go
/// through their own pipeline, and the line pipeline through its own uniform
/// layout.
#[test]
fn a_deferred_drifting_boundary_moves_every_geometry_pipeline() {
    use crate::layout::{CornerRadii, Point, Rect};
    use crate::render::primitives::{LinePrimitive, PathCommand, PathPrimitive, RectPrimitive};
    use crate::style::{Color, Stroke};

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    // Nothing fits a zero budget: every population is deferred.
    renderer.set_population_budget(std::time::Duration::ZERO);
    // Four red bands, each 60 px wide from x = 0, centred on these rows.
    let rows = [
        ("sharp rect", 10),
        ("rounded rect", 35),
        ("line", 60),
        ("path", 85),
    ];
    let primitives = vec![
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 60.0, 20.0), Color::RED),
        Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(0.0, 25.0, 60.0, 20.0))
                .fill(Color::RED)
                .corner_radii(CornerRadii::all(6.0)),
        ),
        Primitive::Line(LinePrimitive::new(
            Point::new(0.0, 60.0),
            Point::new(60.0, 60.0),
            Stroke::new(Color::RED, 10.0),
        )),
        Primitive::Path(
            PathPrimitive::new(vec![
                PathCommand::MoveTo(Point::new(0.0, 85.0)),
                PathCommand::LineTo(Point::new(60.0, 85.0)),
            ])
            .stroke(Stroke::new(Color::RED, 10.0)),
        ),
    ];
    let slice = crate::render::BoundarySlice {
        boundary_id: crate::interaction::ElementId::next_unique(),
        capture_id: crate::render::BoundaryCaptureId::next(),
        start: 0,
        end: primitives.len(),
        cache_hit: true,
        replay_delta: Some(crate::layout::Transform2D::translate(DRIFT_X, 0.0)),
    };

    let rgba = render_drift_frame(
        &fixture,
        &mut renderer,
        &primitives,
        std::slice::from_ref(&slice),
    );
    assert!(
        !renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id),
        "the population was deferred"
    );
    let width = DRIFT_VIEWPORT.0;
    for (pipeline, y) in rows {
        assert_eq!(
            (
                paint_at(&rgba, width, 30, y),
                paint_at(&rgba, width, 130, y)
            ),
            (Paint::Neither, Paint::Red),
            "{pipeline}"
        );
    }
    assert_eq!(errors.get(), 0);
}

/// Slices drawn uncached back to back share a pipeline, so nothing but the
/// offset tells their batches apart: each must be drawn under its own.
#[test]
fn deferred_boundaries_drawn_back_to_back_each_keep_their_own_delta() {
    use crate::layout::{Rect, Transform2D};
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::ZERO);
    // Three 40 px wide bands captured at x = 0: the first has not moved,
    // the second moved by 100 px, the third by 50 px.
    let primitives = vec![
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 40.0, 30.0), Color::RED),
        Primitive::filled_rect(Rect::from_xywh(0.0, 35.0, 40.0, 30.0), Color::BLUE),
        Primitive::filled_rect(Rect::from_xywh(0.0, 70.0, 40.0, 30.0), Color::RED),
    ];
    let deltas = [
        None,
        Some(Transform2D::translate(100.0, 0.0)),
        Some(Transform2D::translate(50.0, 0.0)),
    ];
    let slices: Vec<crate::render::BoundarySlice> = deltas
        .iter()
        .enumerate()
        .map(|(index, delta)| crate::render::BoundarySlice {
            boundary_id: crate::interaction::ElementId::next_unique(),
            capture_id: crate::render::BoundaryCaptureId::next(),
            start: index,
            end: index + 1,
            cache_hit: true,
            replay_delta: *delta,
        })
        .collect();

    let rgba = render_drift_frame(&fixture, &mut renderer, &primitives, &slices);
    let width = DRIFT_VIEWPORT.0;
    let row = |y: u32| [20, 70, 120].map(|x| paint_at(&rgba, width, x, y));
    assert_eq!(row(15), [Paint::Red, Paint::Neither, Paint::Neither]);
    assert_eq!(row(50), [Paint::Neither, Paint::Neither, Paint::Blue]);
    assert_eq!(row(85), [Paint::Neither, Paint::Red, Paint::Neither]);
    assert_eq!(errors.get(), 0);
}

/// A boundary whose body holds a group is never geometry-cached: it is drawn
/// uncached on every frame. That draw must apply the slice's `replay_delta`
/// as well, and move the group's clip with its content.
#[test]
fn an_uncacheable_drifting_boundary_is_drawn_at_its_current_position() {
    use crate::layout::Rect;
    use crate::render::primitives::GroupPrimitive;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    // A red rect at x 0..40, and below it a blue rect twice as wide that a
    // clip cuts down to x 0..40.
    let primitives = vec![
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 40.0, 40.0), Color::RED),
        Primitive::Group(
            GroupPrimitive::with_primitives(vec![Primitive::filled_rect(
                Rect::from_xywh(0.0, 50.0, 80.0, 40.0),
                Color::BLUE,
            )])
            .clip(Rect::from_xywh(0.0, 50.0, 40.0, 40.0)),
        ),
    ];
    let slice = crate::render::BoundarySlice {
        boundary_id: crate::interaction::ElementId::next_unique(),
        capture_id: crate::render::BoundaryCaptureId::next(),
        start: 0,
        end: primitives.len(),
        cache_hit: true,
        replay_delta: Some(crate::layout::Transform2D::translate(DRIFT_X, 0.0)),
    };

    let rgba = render_drift_frame(
        &fixture,
        &mut renderer,
        &primitives,
        std::slice::from_ref(&slice),
    );
    assert!(
        !renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id),
        "a body with a group is not geometry-cacheable"
    );
    let width = DRIFT_VIEWPORT.0;
    assert_eq!(drift_spots(&rgba), (Paint::Neither, Paint::Red));
    assert_eq!(paint_at(&rgba, width, 20, 70), Paint::Neither);
    assert_eq!(paint_at(&rgba, width, 120, 70), Paint::Blue);
    assert_eq!(
        paint_at(&rgba, width, 160, 70),
        Paint::Neither,
        "the clip moved with the content it cuts"
    );
    assert_eq!(errors.get(), 0);
}

// ---------- PF-10: slices drawn in one frame do not leak state into each other ----------

/// The renderer's in-flight slice state after a frame: none of it may
/// outlive the slice that set it.
fn assert_no_slice_state_survives_the_frame(renderer: &UnifiedRenderer, context: &str) {
    assert_eq!(
        renderer.tessellating_boundary_slice_uniform_override, None,
        "{context}: a slice's uniform override outlived the slice"
    );
    assert!(
        !renderer.tessellating_boundary_slice_no_depth,
        "{context}: a slice's depth mode outlived the slice"
    );
}

/// PF-10 (M1): three slices on one pipeline: a replayed one that has not
/// moved, a deferred one that has, and a deferred one that has not. The
/// draw state must record which uniform each dynamic draw bound, or the
/// third slice is drawn under the second one's offset.
#[test]
fn a_resting_slice_drawn_after_a_drifting_one_is_not_moved_by_its_offset() {
    use crate::layout::{Rect, Transform2D};
    use crate::render::{BoundaryCaptureId, BoundarySlice};
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    // Three 40 px wide bands captured at x = 0, one below the other.
    let mut primitives = vec![Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, 40.0, 30.0),
        Color::RED,
    )];
    primitives.extend(
        (0..8).map(|_| Primitive::filled_rect(Rect::from_xywh(0.0, 35.0, 40.0, 30.0), Color::BLUE)),
    );
    primitives.extend(
        (0..8).map(|_| Primitive::filled_rect(Rect::from_xywh(0.0, 70.0, 40.0, 30.0), Color::RED)),
    );
    let slice = |start: usize, end: usize, replay_delta: Option<Transform2D>| BoundarySlice {
        boundary_id: crate::interaction::ElementId::next_unique(),
        capture_id: BoundaryCaptureId::next(),
        start,
        end,
        cache_hit: true,
        replay_delta,
    };
    let slices = [
        slice(0, 1, None),
        slice(1, 9, Some(Transform2D::translate(100.0, 0.0))),
        slice(9, 17, None),
    ];

    // The first slice alone, with room to populate: it replays from here on.
    renderer.set_population_budget(std::time::Duration::MAX);
    render_drift_frame(&fixture, &mut renderer, &primitives, &slices[..1]);
    // No frame has room after that: the other two stay deferred.
    renderer.set_population_budget(std::time::Duration::ZERO);

    let width = DRIFT_VIEWPORT.0;
    for frame in 0..3 {
        let rgba = render_drift_frame(&fixture, &mut renderer, &primitives, &slices);
        let row = |y: u32| [20, 120].map(|x| paint_at(&rgba, width, x, y));
        let retained: Vec<bool> = slices
            .iter()
            .map(|slice| {
                renderer
                    .boundary_geometry_cache
                    .contains_key(&slice.boundary_id)
            })
            .collect();
        assert_eq!(retained, [true, false, false], "frame {frame}");
        assert_eq!(
            row(15),
            [Paint::Red, Paint::Neither],
            "frame {frame}: the replayed slice stays where it was captured"
        );
        assert_eq!(
            row(50),
            [Paint::Neither, Paint::Blue],
            "frame {frame}: the drifting slice is drawn 100 px to the right"
        );
        assert_eq!(
            row(85),
            [Paint::Red, Paint::Neither],
            "frame {frame}: the resting slice after it has not moved"
        );
        assert_no_slice_state_survives_the_frame(&renderer, "after the frame");
    }
    assert_eq!(errors.get(), 0);
}

/// PF-10 (M2, M3): a drifting plain slice, then a drifting slice whose
/// body holds a group. The first is drawn under a uniform override (while
/// deferred, and on the frame that populates it); the second moves its
/// primitives on the CPU. Each must end up moved by its own delta, and the
/// first slice's override must be gone when it is done.
#[test]
fn a_drifting_group_slice_after_a_drifting_plain_slice_moves_by_its_own_delta() {
    use crate::layout::{Rect, Transform2D};
    use crate::render::primitives::GroupPrimitive;
    use crate::render::{BoundaryCaptureId, BoundarySlice};
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    for (label, budget) in [
        ("deferred", std::time::Duration::ZERO),
        ("populating", std::time::Duration::MAX),
    ] {
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(budget);
        let primitives = vec![
            Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 40.0, 30.0), Color::RED),
            // Two primitives, so that the second body is not one lone clip
            // group.
            Primitive::filled_rect(Rect::from_xywh(0.0, 50.0, 40.0, 30.0), Color::BLUE),
            Primitive::Group(
                GroupPrimitive::with_primitives(vec![Primitive::filled_rect(
                    Rect::from_xywh(0.0, 85.0, 40.0, 10.0),
                    Color::BLUE,
                )])
                .clip(Rect::from_xywh(0.0, 85.0, 40.0, 10.0)),
            ),
        ];
        let slice = |start: usize, end: usize, dx: f32| BoundarySlice {
            boundary_id: crate::interaction::ElementId::next_unique(),
            capture_id: BoundaryCaptureId::next(),
            start,
            end,
            cache_hit: true,
            replay_delta: Some(Transform2D::translate(dx, 0.0)),
        };
        let slices = [slice(0, 1, 100.0), slice(1, 3, 50.0)];
        let width = DRIFT_VIEWPORT.0;
        for frame in 0..2 {
            let rgba = render_drift_frame(&fixture, &mut renderer, &primitives, &slices);
            let columns = [20, 70, 120, 170];
            assert_eq!(
                columns.map(|x| paint_at(&rgba, width, x, 15)),
                [Paint::Neither, Paint::Neither, Paint::Red, Paint::Neither],
                "{label}, frame {frame}: the plain slice moved 100 px"
            );
            for y in [65, 90] {
                assert_eq!(
                    columns.map(|x| paint_at(&rgba, width, x, y)),
                    [Paint::Neither, Paint::Blue, Paint::Neither, Paint::Neither],
                    "{label}, frame {frame}: the group slice moved 50 px (row {y})"
                );
            }
            assert_no_slice_state_survives_the_frame(&renderer, label);
        }
        assert_eq!(errors.get(), 0);
    }
}

/// PF-10: the uncached draw of a drifting slice that holds a group moves
/// each primitive on the CPU. The delta is a world-side move, so it has to
/// wrap a primitive's own stored transform, not slot underneath it: a rect
/// stored under a scale of 2 moves by the delta, not by twice the delta.
#[test]
fn an_uncacheable_drifting_boundary_moves_a_scaled_rect_on_the_world_side() {
    use crate::layout::{Rect, Transform2D};
    use crate::render::primitives::{GroupPrimitive, RectPrimitive};
    use crate::render::{BoundaryCaptureId, BoundarySlice};
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let doubled = |bounds: Rect, color: Color| {
        Primitive::Rect(
            RectPrimitive::new(bounds)
                .fill(color)
                .transform(Transform2D::scale(2.0, 2.0)),
        )
    };
    let primitives = vec![
        // A clip group: a red rect at x 0..40, y 0..20, and inside the same
        // group a blue rect stored at half size, which the scale puts at
        // x 10..30, y 30..40.
        Primitive::Group(
            GroupPrimitive::with_primitives(vec![
                Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 40.0, 20.0), Color::RED),
                doubled(Rect::from_xywh(5.0, 15.0, 10.0, 5.0), Color::BLUE),
            ])
            .clip(Rect::from_xywh(0.0, 0.0, 40.0, 50.0)),
        ),
        // Beside the group: another doubled rect, at x 10..30, y 60..80.
        doubled(Rect::from_xywh(5.0, 30.0, 10.0, 10.0), Color::BLUE),
    ];
    let slice = BoundarySlice {
        boundary_id: crate::interaction::ElementId::next_unique(),
        capture_id: BoundaryCaptureId::next(),
        start: 0,
        end: primitives.len(),
        cache_hit: true,
        replay_delta: Some(Transform2D::translate(DRIFT_X, 0.0)),
    };

    let rgba = render_drift_frame(
        &fixture,
        &mut renderer,
        &primitives,
        std::slice::from_ref(&slice),
    );
    let width = DRIFT_VIEWPORT.0;
    let at = |x: u32, y: u32| paint_at(&rgba, width, x, y);
    assert_eq!((at(20, 10), at(120, 10)), (Paint::Neither, Paint::Red));
    assert_eq!(
        (at(20, 35), at(120, 35)),
        (Paint::Neither, Paint::Blue),
        "the doubled rect inside the group moved by the delta"
    );
    assert_eq!(
        (at(20, 70), at(120, 70)),
        (Paint::Neither, Paint::Blue),
        "the doubled rect beside the group moved by the delta"
    );
    assert_eq!(errors.get(), 0);
}

/// PF-10: the budget clock is read again for every slice. A population
/// that fitted when its frame began does not fit once an earlier population
/// in the same frame has spent the slack.
#[test]
fn a_population_is_charged_what_an_earlier_one_spent_in_the_same_frame() {
    use std::time::{Duration, Instant};

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, _errors) = renderer_with_error_counter(&fixture);
    // A cost model with no cost: only the time the frame has spent can rule
    // a population out.
    renderer.population_gate = population_gate::PopulationGate::new(
        Duration::MAX,
        population_gate::UploadCost {
            fixed_ns: 0.0,
            segment_ns: 0.0,
        },
    );
    let viewport = Size::new(200.0, 100.0);
    let (large, large_slice) =
        drifting_rects_boundary(crate::interaction::ElementId::next_unique(), 4_000, None);
    let (small, small_slice) = rect_boundary();

    let frame_started = Instant::now();
    renderer.population_gate.begin_frame(|| frame_started);
    assert!(
        offer_boundary(&mut renderer, &large_slice, &large, viewport),
        "an unbounded budget admits the first population"
    );
    assert!(
        renderer
            .boundary_geometry_cache
            .contains_key(&large_slice.boundary_id)
    );
    // From here on the frame's budget is half of what it has already spent.
    // One rect would fit a frame that had spent nothing: only the time the
    // first population took rules it out.
    let spent = frame_started.elapsed();
    renderer.set_population_budget(spent / 2);
    assert!(offer_boundary(
        &mut renderer,
        &small_slice,
        &small,
        viewport
    ));
    assert!(
        !renderer
            .boundary_geometry_cache
            .contains_key(&small_slice.boundary_id),
        "the frame has spent {spent:?}: the second population is deferred"
    );
    renderer.population_gate.end_frame();

    assert!(offer_boundary_outside_a_frame(
        &mut renderer,
        &small_slice,
        &small,
        viewport
    ));
    assert!(
        renderer
            .boundary_geometry_cache
            .contains_key(&small_slice.boundary_id),
        "the same population fits a frame that has spent nothing"
    );
}

/// PF-12: the gate reads the frame's clock after the slice is tessellated.
/// The tessellation draws the slice whether or not its geometry is then
/// retained, so its time is the frame's, and an upload must fit what is
/// left after it.
///
/// PF-20: the gate's clock is held still here, an hour ahead of the wall
/// clock, and the end of the tessellation moves it on by a millisecond. The
/// frame has therefore spent exactly that millisecond when its slice is
/// gated, however the test's thread was scheduled: a budget one nanosecond
/// short of it defers the upload (which costs nothing in this model), and a
/// budget of the millisecond admits it. A clock read before the tessellation
/// finds the frame at its start, and the wall clock finds it not begun:
/// either admits under the short budget.
///
/// The test used to start the frame 100 us after the offer and wait for a
/// real tessellation to cross that instant. A thread descheduled for that
/// long crossed it for a clock read too early as well, and a fast machine
/// need not cross it at all.
#[test]
fn a_slice_s_tessellation_is_charged_to_the_frame_before_its_upload_is_gated() {
    use std::time::{Duration, Instant};

    use population_gate::{PopulationGate, UploadCost, Work};

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, _errors) = renderer_with_error_counter(&fixture);
    // A cost model with no cost: only the time the frame has spent can rule
    // a population out.
    let free = UploadCost {
        fixed_ns: 0.0,
        segment_ns: 0.0,
    };
    let tessellation = Duration::from_millis(1);
    let frame_started = Instant::now() + Duration::from_hours(1);
    let viewport = Size::new(200.0, 100.0);

    // Offer a boundary of its own in a frame of `budget`, and report whether
    // its geometry was retained.
    let retained_in_a_frame_of = |renderer: &mut UnifiedRenderer, budget: Duration| -> bool {
        let (primitives, slice) = rect_boundary();
        renderer.population_gate = PopulationGate::new(budget, free);
        renderer
            .population_gate
            .stop_clock(frame_started, &[(Work::Tessellation, tessellation)]);
        renderer.population_gate.begin_frame(|| frame_started);
        assert!(offer_boundary(renderer, &slice, &primitives, viewport));
        renderer.population_gate.end_frame();
        renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id)
    };

    assert!(
        !retained_in_a_frame_of(&mut renderer, tessellation - Duration::from_nanos(1)),
        "the frame had spent the slice's tessellation when its upload was gated"
    );
    assert!(
        retained_in_a_frame_of(&mut renderer, tessellation),
        "the tessellation is all the frame had spent"
    );
}

/// What the gate learns from is the retaining of a population's segments on
/// the render thread: giving the slice batches of its own, taking its blocks
/// and listing its segments, while the slice is handled, and recording the
/// copies that fill the blocks, once the frame's buffers are written.
/// Dropping what was retained for the boundary before, ahead of them, is no
/// part of it: that frees an entry, and is not what retaining these segments
/// costs. Nor is the fold of the body's paint bounds between them: it
/// measures the body's text, 40 us for a label, and inside the sample that
/// would be learned as the cost of retaining one segment.
///
/// The gate's clock is held still, and each of those pieces of work moves it
/// on by a time of its own, so the sample says which of them it spans.
///
/// The second frame holds two boundaries: one rect, then two. The second
/// one's rects coalesced into the batch of the first, so its population
/// splits that batch, and its sample is the last the gate was handed. It is
/// told from the first one's by its bytes.
#[test]
fn a_population_s_sample_is_its_split_its_preparation_and_the_recording_of_its_copies() {
    use std::time::{Duration, Instant};

    use population_gate::{Upload, Work};

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let (texture, view) = scissor_test_target(&fixture, 200, 100);
    renderer.set_population_budget(Duration::MAX);
    renderer.population_gate.stop_clock(
        Instant::now() + Duration::from_hours(1),
        &[
            (Work::Tessellation, Duration::from_micros(400)),
            (Work::Release, Duration::from_micros(70)),
            (Work::Split, Duration::from_micros(9)),
            (Work::Preparation, Duration::from_micros(3)),
            (Work::PaintBounds, Duration::from_micros(40)),
            (Work::Copies, Duration::from_micros(2)),
        ],
    );
    // One rect: one segment of 4 vertices and 6 indices.
    let one_rect = Upload {
        segments: 1,
        bytes: 4 * std::mem::size_of::<UnifiedVertex>() + 6 * std::mem::size_of::<u32>(),
    };
    let sample = Some((one_rect, Duration::from_micros(9 + 3 + 2)));

    let (primitives, slice) = rect_boundary();
    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &primitives,
        std::slice::from_ref(&slice),
        Size::new(200.0, 100.0),
    );
    assert_eq!(renderer.boundary_populations, 1);
    assert_eq!(
        renderer.population_gate.last_sample(),
        sample,
        "the split, the preparation and the copies, without the tessellation, the drop and the \
         paint bounds"
    );

    let mut primitives = one_rect_body(0.0, crate::style::Color::RED);
    primitives.extend(one_rect_body(100.0, crate::style::Color::RED));
    primitives.extend(one_rect_body(150.0, crate::style::Color::RED));
    let first = hit_slice_over(&primitives[..1]);
    let second = crate::render::BoundarySlice {
        start: 1,
        end: 3,
        ..hit_slice_over(&primitives)
    };
    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &primitives,
        &[first, second],
        Size::new(200.0, 100.0),
    );
    assert_eq!(renderer.boundary_populations, 3);
    assert_eq!(
        renderer.scratch_batches.len(),
        2,
        "the second boundary's rects were split from the batch of the first"
    );
    let two_rects = Upload {
        segments: 1,
        bytes: 2 * one_rect.bytes,
    };
    assert_eq!(
        renderer.population_gate.last_sample(),
        Some((two_rects, Duration::from_micros(9 + 3 + 2))),
        "the same of a population that split a batch"
    );
    assert_eq!(errors.get(), 0);
}

/// A population is a sample once its copies are recorded, and not before:
/// the gate is told what the whole of it took. A frame that returns before
/// its main pass records none, and drops what it populated, so it teaches
/// the gate nothing.
#[test]
fn a_population_whose_copies_are_never_recorded_is_no_sample() {
    use std::time::Duration;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let (primitives, slice) = rect_boundary();
    let (texture, view) = scissor_test_target(&fixture, 200, 100);
    renderer.set_population_budget(Duration::MAX);

    // A viewport without height: the slice is tessellated and populated,
    // and the frame ends there.
    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &primitives,
        std::slice::from_ref(&slice),
        Size::new(200.0, 0.0),
    );
    assert_eq!(renderer.boundary_populations, 1, "the frame populated");
    assert_eq!(
        renderer.population_gate.last_sample(),
        None,
        "its copies were never recorded"
    );

    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &primitives,
        std::slice::from_ref(&slice),
        Size::new(200.0, 100.0),
    );
    assert_eq!(renderer.boundary_populations, 2);
    assert!(
        renderer.population_gate.last_sample().is_some(),
        "the frame that recorded the copies is the sample"
    );
    assert_eq!(errors.get(), 0);
}

// ---------- PF-11: a frame that draws nothing leaves no uniform override behind ----------

/// PF-11: a frame that ends with no batches returns before the main pass,
/// which is where a frame's uniform overrides are dropped. An override it
/// built must not survive it: overrides are looked up by offset alone, so
/// the next frame's slice with the same drift would be drawn through bind
/// groups made for another frame, and another viewport.
#[test]
fn a_frame_that_draws_nothing_leaves_no_uniform_override_for_the_next() {
    use crate::layout::{Rect, Transform2D};
    use crate::render::{BoundaryCaptureId, BoundarySlice};
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let drifting = |capture_id| BoundarySlice {
        boundary_id: crate::interaction::ElementId::next_unique(),
        capture_id,
        start: 0,
        end: 1,
        cache_hit: true,
        replay_delta: Some(Transform2D::translate(DRIFT_X, 0.0)),
    };

    // A 200 px wide frame whose only content paints nothing.
    let nothing = vec![Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, 40.0, 40.0),
        Color::TRANSPARENT,
    )];
    let (texture, view) = scissor_test_target(&fixture, 200, 100);
    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &nothing,
        &[drifting(BoundaryCaptureId::next())],
        Size::new(200.0, 100.0),
    );
    let left_behind = renderer.scratch_boundary_uniform_overrides.len();

    // A 400 px wide frame with a red rect under the same drift.
    let red = one_rect_body(0.0, Color::RED);
    let (texture, view) = scissor_test_target(&fixture, 400, 100);
    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &red,
        &[drifting(BoundaryCaptureId::next())],
        Size::new(400.0, 100.0),
    );
    let rgba = read_target_rgba(&fixture, &texture, 400, 100);
    assert_eq!(
        [20, 120, 240].map(|x| paint_at(&rgba, 400, x, 20)),
        [Paint::Neither, Paint::Red, Paint::Neither],
        "the rect is drawn 100 px to the right in this frame's viewport"
    );
    assert_eq!(left_behind, 0, "the empty frame's override outlived it");
    assert_eq!(errors.get(), 0);
}

// ---------- PF-9: adjacent slices each keep their retained geometry ----------

/// PF-9: two slices next to each other that populate in the same frame.
/// Their batches share a pipeline, a scissor and a depth mode, so the
/// second slice's first batch coalesces into the first slice's. The
/// snapshot must still retain the second slice's geometry: with none
/// retained, the boundary is gone from the next frame on.
#[test]
fn adjacent_slices_populated_in_one_frame_each_retain_their_geometry() {
    use crate::render::{BoundaryCaptureId, BoundarySlice};
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let mut primitives = one_rect_body(0.0, Color::RED);
    primitives.extend(one_rect_body(100.0, Color::RED));
    let slices: Vec<BoundarySlice> = (0..2)
        .map(|index| BoundarySlice {
            boundary_id: crate::interaction::ElementId::next_unique(),
            capture_id: BoundaryCaptureId::next(),
            start: index,
            end: index + 1,
            cache_hit: true,
            replay_delta: None,
        })
        .collect();

    for frame in 0..3 {
        let rgba = render_drift_frame(&fixture, &mut renderer, &primitives, &slices);
        assert_eq!(
            body_spots(&rgba),
            (Paint::Red, Paint::Red),
            "frame {frame}: both boundaries are painted"
        );
        let segments: Vec<usize> = slices
            .iter()
            .map(|slice| {
                renderer.boundary_geometry_cache[&slice.boundary_id]
                    .segments
                    .len()
            })
            .collect();
        assert_eq!(
            segments,
            [1, 1],
            "frame {frame}: each retains its own geometry"
        );
    }
    assert_eq!(errors.get(), 0);
}

// ---------- Every path that draws a boundary slice shows the same pixels ----------

/// What the boundary under test holds in the path table below.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TableBody {
    /// Two plain rects: geometry the renderer retains.
    Plain,
    /// A rect, a line and a path: retained geometry in three pipelines,
    /// each with a vertex buffer and a base vertex of its own.
    ThreePipelines,
    /// A rect, a line, a path and a rect with rounded corners: retained
    /// geometry in every pipeline.
    EveryPipeline,
    /// One clip group and nothing else, with content that overflows the
    /// clip on three sides (PF-8).
    LoneClipGroup,
    /// One clip group that cuts into a rect, a line and a path: retained
    /// in three pipelines under one scissor while it has not drifted.
    ThreePipelinesInAClip,
    /// A plain rect and a clip group: never retained.
    WithGroup,
}

impl TableBody {
    fn primitives(self) -> Vec<Primitive> {
        use crate::layout::Rect;
        use crate::render::primitives::GroupPrimitive;
        use crate::style::Color;

        let red = |x, y, w, h| Primitive::filled_rect(Rect::from_xywh(x, y, w, h), Color::RED);
        let blue = |x, y, w, h| Primitive::filled_rect(Rect::from_xywh(x, y, w, h), Color::BLUE);
        // A rect, a line and a path, each 30 px wide from x = 10, on rows
        // of their own below the neighbours' row.
        let three_pipelines = || {
            use crate::layout::Point;
            use crate::render::primitives::{PathCommand, PathPrimitive};
            use crate::style::Stroke;
            vec![
                red(10.0, 12.0, 30.0, 12.0),
                Primitive::line(
                    Point::new(10.0, 36.0),
                    Point::new(40.0, 36.0),
                    Stroke::new(Color::BLUE, 4.0),
                ),
                Primitive::Path(
                    PathPrimitive::new(vec![
                        PathCommand::MoveTo(Point::new(10.0, 50.0)),
                        PathCommand::LineTo(Point::new(40.0, 50.0)),
                        PathCommand::LineTo(Point::new(25.0, 64.0)),
                    ])
                    .stroke(Stroke::new(Color::RED, 3.0)),
                ),
            ]
        };
        match self {
            Self::Plain => vec![red(10.0, 10.0, 30.0, 20.0), blue(10.0, 40.0, 30.0, 20.0)],
            Self::ThreePipelines => three_pipelines(),
            Self::EveryPipeline => {
                let mut body = three_pipelines();
                body.push(Primitive::Rect(
                    crate::render::primitives::RectPrimitive::new(Rect::from_xywh(
                        10.0, 68.0, 30.0, 10.0,
                    ))
                    .fill(Color::BLUE)
                    .corner_radii(crate::layout::CornerRadii::all(3.0)),
                ));
                body
            }
            Self::ThreePipelinesInAClip => vec![Primitive::Group(
                GroupPrimitive::with_primitives(three_pipelines())
                    .clip(Rect::from_xywh(18.0, 16.0, 16.0, 42.0)),
            )],
            Self::LoneClipGroup => vec![Primitive::Group(
                GroupPrimitive::with_primitives(vec![
                    red(0.0, 10.0, 60.0, 20.0),
                    blue(10.0, 40.0, 30.0, 40.0),
                ])
                .clip(Rect::from_xywh(10.0, 10.0, 30.0, 50.0)),
            )],
            Self::WithGroup => vec![
                red(10.0, 10.0, 30.0, 20.0),
                Primitive::Group(
                    GroupPrimitive::with_primitives(vec![blue(0.0, 40.0, 80.0, 30.0)])
                        .clip(Rect::from_xywh(10.0, 40.0, 30.0, 20.0)),
                ),
            ],
        }
    }
}

/// One row of the path table: a frame's primitives and slices, with every
/// slice a cache hit of its own capture.
struct TableSnapshot {
    primitives: Vec<Primitive>,
    slices: Vec<crate::render::BoundarySlice>,
    /// The boundary under test (the neighbours, if any, sit around it).
    subject: crate::interaction::ElementId,
}

impl TableSnapshot {
    /// The boundary under test holds `body`, captured where
    /// [`TableBody::primitives`] puts it and drifted by `delta` since.
    /// With `adjacent`, a one-rect boundary sits before it in the stream
    /// and another after it, each under the same delta, so that all three
    /// draw with one batch key.
    fn new(body: TableBody, delta: Option<crate::layout::Transform2D>, adjacent: bool) -> Self {
        use crate::layout::Rect;
        use crate::render::{BoundaryCaptureId, BoundarySlice};
        use crate::style::Color;

        let mut primitives = Vec::new();
        let mut slices = Vec::new();
        let mut push = |primitives: &mut Vec<Primitive>, body: Vec<Primitive>| {
            let id = crate::interaction::ElementId::next_unique();
            let start = primitives.len();
            primitives.extend(body);
            slices.push(BoundarySlice {
                boundary_id: id,
                capture_id: BoundaryCaptureId::next(),
                start,
                end: primitives.len(),
                cache_hit: true,
                replay_delta: delta,
            });
            id
        };
        let neighbour = |x: f32| {
            vec![Primitive::filled_rect(
                Rect::from_xywh(x, 0.0, 20.0, 8.0),
                Color::RED,
            )]
        };
        if adjacent {
            push(&mut primitives, neighbour(60.0));
        }
        let subject = push(&mut primitives, body.primitives());
        if adjacent {
            push(&mut primitives, neighbour(90.0));
        }
        Self {
            primitives,
            slices,
            subject,
        }
    }

    /// The same frame with every slice at rest: what its producers emitted
    /// before the boundaries moved.
    fn at_rest(&self) -> Vec<crate::render::BoundarySlice> {
        self.slices
            .iter()
            .map(|slice| crate::render::BoundarySlice {
                replay_delta: None,
                ..*slice
            })
            .collect()
    }

    /// The same frame with every slice a `cache_hit = false` emission.
    fn as_misses(&self) -> Vec<crate::render::BoundarySlice> {
        self.slices
            .iter()
            .map(|slice| crate::render::BoundarySlice {
                cache_hit: false,
                ..*slice
            })
            .collect()
    }

    /// What the frame must look like: its primitives moved by the delta on
    /// the CPU and drawn with no boundary annotation at all.
    fn reference(&self, fixture: &test_gpu_fixture::TestGpuFixture) -> Vec<u8> {
        let delta = self.slices[0].replay_delta;
        let moved: Vec<Primitive> = self
            .primitives
            .iter()
            .map(|primitive| match delta {
                Some(delta) => primitive.pre_transformed(&delta),
                None => primitive.clone(),
            })
            .collect();
        render_drift_frame(fixture, &mut reference_renderer(fixture), &moved, &[])
    }
}

/// Where two frames differ, for a failure message: how many pixels, and
/// the first one.
fn frame_difference(got: &[u8], want: &[u8]) -> Option<String> {
    frame_difference_at_width(got, want, DRIFT_VIEWPORT.0)
}

/// [`frame_difference`] for two frames `width` px wide.
fn frame_difference_at_width(got: &[u8], want: &[u8], width: u32) -> Option<String> {
    assert_eq!(got.len(), want.len(), "the frames are of one size");
    let width = width as usize;
    let differing: Vec<usize> = got
        .chunks_exact(4)
        .zip(want.chunks_exact(4))
        .enumerate()
        .filter(|(_, (got, want))| got != want)
        .map(|(index, _)| index)
        .collect();
    let first = *differing.first()?;
    Some(format!(
        "{} pixels differ, the first at ({}, {}): got {:?}, want {:?}",
        differing.len(),
        first % width,
        first / width,
        &got[first * 4..first * 4 + 4],
        &want[first * 4..first * 4 + 4],
    ))
}

/// Run every path that can draw one row of the path table, and note in
/// `failures` each frame that differs from the row's reference frame, or
/// that left the subject's geometry retained when it should not be (or the
/// other way round).
fn check_table_row(
    fixture: &test_gpu_fixture::TestGpuFixture,
    body: TableBody,
    delta: Option<crate::layout::Transform2D>,
    adjacent: bool,
    failures: &mut Vec<String>,
) {
    use std::time::Duration;

    let row = format!(
        "{body:?}, {}, {}",
        if delta.is_some() {
            "drifted"
        } else {
            "at rest"
        },
        if adjacent {
            "between neighbours"
        } else {
            "alone"
        },
    );
    let snapshot = TableSnapshot::new(body, delta, adjacent);
    let want = snapshot.reference(fixture);
    assert!(
        want.chunks_exact(4).any(|pixel| pixel[3] != 0),
        "{row}: the reference frame paints something"
    );
    // Whether the renderer may retain the subject's geometry for this row:
    // a body with a group in it is never retained, and a lone clip group
    // only while it has not drifted.
    let retainable = match body {
        TableBody::Plain | TableBody::ThreePipelines | TableBody::EveryPipeline => true,
        TableBody::LoneClipGroup | TableBody::ThreePipelinesInAClip => delta.is_none(),
        TableBody::WithGroup => false,
    };
    let mut check = |path: &str,
                     renderer: &mut UnifiedRenderer,
                     slices: &[crate::render::BoundarySlice],
                     retained: bool| {
        let got = render_drift_frame(fixture, renderer, &snapshot.primitives, slices);
        if let Some(difference) = frame_difference(&got, &want) {
            failures.push(format!("{row}: {path}: {difference}"));
        }
        let is = renderer
            .boundary_geometry_cache
            .contains_key(&snapshot.subject);
        if is != retained {
            failures.push(format!(
                "{row}: {path}: the subject's geometry is {}retained",
                if is { "" } else { "not " }
            ));
        }
        assert_no_slice_state_survives_the_frame(renderer, &row);
    };
    let renderer_with_budget = |budget: Duration| {
        let (mut renderer, errors) = renderer_with_error_counter(fixture);
        renderer.set_population_budget(budget);
        (renderer, errors)
    };
    let no_gpu_errors = |errors: &crate::graphics::GpuErrorCount, path: &str| {
        assert_eq!(errors.get(), 0, "{row}: {path}");
    };

    // Room to populate: the first frame populates what it can retain, and
    // the later ones replay it.
    let (mut renderer, errors) = renderer_with_budget(Duration::MAX);
    for path in [
        "the populating frame",
        "the first replay",
        "the second replay",
    ] {
        check(path, &mut renderer, &snapshot.slices, retainable);
    }
    no_gpu_errors(&errors, "populate and replay");

    // No room at all: every frame draws the slices uncached.
    let (mut renderer, errors) = renderer_with_budget(Duration::ZERO);
    for path in ["deferred, first frame", "deferred, second frame"] {
        check(path, &mut renderer, &snapshot.slices, false);
    }
    no_gpu_errors(&errors, "deferred");

    let (mut renderer, errors) = renderer_with_budget(Duration::MAX);
    if delta.is_some() {
        // Populated while the boundaries stood still, then replayed from
        // that geometry once they drifted.
        let at_rest = snapshot.at_rest();
        for _ in 0..2 {
            render_drift_frame(fixture, &mut renderer, &snapshot.primitives, &at_rest);
        }
        for path in ["drifted after resting", "drifted, the next frame"] {
            check(path, &mut renderer, &snapshot.slices, retainable);
        }
        no_gpu_errors(&errors, "drifted after resting");
    } else {
        // Not a cache hit: drawn uncached and never retained. (A
        // `cache_hit = false` slice carries no delta.)
        let misses = snapshot.as_misses();
        for path in ["a cache miss", "a second cache miss"] {
            check(path, &mut renderer, &misses, false);
        }
        no_gpu_errors(&errors, "cache misses");
    }
}

/// Every path that draws a boundary slice must show the same pixels for
/// the same frame: the replay of retained geometry, the frame that
/// populates it, the uncached draw of a deferred population, and the
/// uncached draw of a slice the renderer does not retain. The table runs
/// them over a slice at rest and a drifted one, three kinds of body, and
/// a slice alone or between neighbours that share its batch key, and
/// compares each frame with the same primitives drawn with no slice at
/// all.
#[test]
fn every_path_that_draws_a_boundary_slice_shows_the_same_pixels() {
    use crate::layout::Transform2D;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let mut failures = Vec::new();
    let mut rows = 0;
    for body in [
        TableBody::Plain,
        TableBody::LoneClipGroup,
        TableBody::WithGroup,
    ] {
        for delta in [None, Some(Transform2D::translate(60.0, 20.0))] {
            for adjacent in [false, true] {
                rows += 1;
                check_table_row(&fixture, body, delta, adjacent, &mut failures);
            }
        }
    }
    assert_eq!(rows, 12);
    // One line per problem: a frame with wrong pixels and the wrong
    // retention is listed twice.
    assert!(
        failures.is_empty(),
        "the path table found {} problems:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The path table for a body in three pipelines. Its retained geometry
/// lies in three vertex buffers, each segment drawing from its pipeline's
/// with that pipeline's base vertex; between neighbours, which draw rects
/// alone, the frame holds vertices before the body in one pipeline and not
/// in the other two. Under a clip the three share one scissor.
#[test]
fn every_path_that_draws_a_slice_in_three_pipelines_shows_the_same_pixels() {
    use crate::layout::Transform2D;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let mut failures = Vec::new();
    let mut rows = 0;
    for body in [TableBody::ThreePipelines, TableBody::ThreePipelinesInAClip] {
        for delta in [None, Some(Transform2D::translate(60.0, 20.0))] {
            for adjacent in [false, true] {
                rows += 1;
                check_table_row(&fixture, body, delta, adjacent, &mut failures);
            }
        }
    }
    assert_eq!(rows, 8);
    assert!(
        failures.is_empty(),
        "the path table found {} problems:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The path table for a body in every pipeline: the three of the table
/// above and the rounded rect pipeline, whose vertices are the largest and
/// whose block is the fourth a population can own.
#[test]
fn every_path_that_draws_a_slice_in_every_pipeline_shows_the_same_pixels() {
    use crate::layout::Transform2D;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let mut failures = Vec::new();
    let mut rows = 0;
    for delta in [None, Some(Transform2D::translate(60.0, 20.0))] {
        for adjacent in [false, true] {
            rows += 1;
            check_table_row(
                &fixture,
                TableBody::EveryPipeline,
                delta,
                adjacent,
                &mut failures,
            );
        }
    }
    assert_eq!(rows, 4);
    assert!(
        failures.is_empty(),
        "the path table found {} problems:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// PF-12: what a population uploads is counted from the batches and the
/// bytes the slice appended. A slice whose first primitives coalesced into
/// the batch before it (PF-9) retains that part as a segment of its own,
/// although it pushed no batch for it.
#[test]
fn a_slice_that_extended_the_batch_before_it_counts_that_part_as_a_segment() {
    use boundary_cache::SnapshotState;
    use population_gate::Upload;

    let geometry = |start_index: u32, end_index: u32| DrawBatch::Geometry {
        pipeline: GeometryPipeline::Unified,
        scissor: None,
        is_opaque: true,
        no_depth: true,
        uniform_override: None,
        start_index,
        end_index,
    };
    let vertex = std::mem::size_of::<UnifiedVertex>();
    // One rect before the slice: 4 vertices, 6 indices, one batch.
    let pre = SnapshotState {
        batch_len: 1,
        index_len: 6,
        vertex_counts: [4, 0, 0, 0],
    };
    // The slice appended two rects: 8 vertices and 12 indices.
    let vertex_bytes_now = 12 * vertex;
    let indices = [0_u32; 18];
    let appended = 8 * vertex + 12 * std::mem::size_of::<u32>();

    // Its first rect went into the batch before it, its second into a
    // batch of its own (another scissor, say).
    let coalesced = [geometry(0, 12), geometry(12, 18)];
    assert_eq!(
        boundary_slice::upload_of_slice(&pre, vertex_bytes_now, &indices, &coalesced),
        Upload {
            segments: 2,
            bytes: appended,
        }
    );
    // Both rects in batches of its own.
    let separate = [geometry(0, 6), geometry(6, 12), geometry(12, 18)];
    assert_eq!(
        boundary_slice::upload_of_slice(&pre, vertex_bytes_now, &indices, &separate),
        Upload {
            segments: 2,
            bytes: appended,
        }
    );
    // The whole slice in the batch before it.
    let swallowed = [geometry(0, 18)];
    assert_eq!(
        boundary_slice::upload_of_slice(&pre, vertex_bytes_now, &indices, &swallowed),
        Upload {
            segments: 1,
            bytes: appended,
        }
    );
    // A slice at the start of the frame has no batch before it.
    let first = SnapshotState {
        batch_len: 0,
        index_len: 0,
        vertex_counts: [0; 4],
    };
    assert_eq!(
        boundary_slice::upload_of_slice(&first, 4 * vertex, &indices[..6], &[geometry(0, 6)]),
        Upload {
            segments: 1,
            bytes: 4 * vertex + 6 * std::mem::size_of::<u32>(),
        }
    );
}

// ---------- PF-17: a retained entry is replayed only under a clip its population covered ----------

/// The size of the [`RedAndBlueSquares`] boundary.
const SQUARES_SIZE: Size = Size::new(140.0, 40.0);
/// A clip that leaves the red square of [`RedAndBlueSquares`] in view and
/// its blue square out.
const CLIP_OVER_RED: crate::layout::Rect = crate::layout::Rect::from_xywh(0.0, 0.0, 80.0, 40.0);
/// A clip around both squares.
const CLIP_OVER_BOTH: crate::layout::Rect = crate::layout::Rect::from_xywh(0.0, 0.0, 160.0, 40.0);

/// A boundary child for the clip tests: a 40x40 red rect at the element's
/// origin and a 40x40 blue one 100 px to its right, so that [`body_spots`]
/// reads one spot inside each.
struct RedAndBlueSquares(crate::interaction::ElementId, crate::component::DirtyFlags);

impl RedAndBlueSquares {
    fn new() -> Self {
        Self(
            crate::interaction::ElementId::new(),
            crate::component::DirtyFlags::default(),
        )
    }
}

impl crate::component::Element for RedAndBlueSquares {
    fn layout(
        &mut self,
        _: crate::layout::BoxConstraints,
        _: &mut crate::component::LayoutCtx,
    ) -> Size {
        SQUARES_SIZE
    }

    fn render(&self, ctx: &mut crate::render::RenderContext, _: Size) {
        use crate::layout::Rect;
        use crate::style::Color;

        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 40.0, 40.0), Color::RED);
        ctx.fill_rect(Rect::from_xywh(100.0, 0.0, 40.0, 40.0), Color::BLUE);
    }

    fn element_id(&self) -> crate::interaction::ElementId {
        self.0
    }

    fn dirty_flags(&self) -> crate::component::DirtyFlags {
        self.1
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::DirtyFlags> {
        Some(&mut self.1)
    }
}

/// Record `element` as one frame: moved by `transform`, and inside `clip`
/// when there is one. The clip stays where it is; only the element moves.
fn record_squares(
    element: &dyn crate::component::Element,
    clip: Option<crate::layout::Rect>,
    transform: crate::layout::Transform2D,
) -> crate::render::RenderContext {
    let mut ctx = crate::render::RenderContext::new();
    let draw = |ctx: &mut crate::render::RenderContext| {
        ctx.with_transform(transform, |inner| element.render(inner, SQUARES_SIZE));
    };
    match clip {
        Some(clip) => ctx.with_clip(clip, draw),
        None => draw(&mut ctx),
    }
    ctx
}

/// A renderer whose frames are what the tests below compare with: it is
/// never given a boundary slice.
fn reference_renderer(fixture: &test_gpu_fixture::TestGpuFixture) -> UnifiedRenderer {
    UnifiedRenderer::new(
        Arc::clone(&fixture.device),
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        Arc::new(Mutex::new(TextSystem::new())),
        &crate::render::ShaderRegistry::new(),
        crate::graphics::GpuErrorCount::default(),
    )
}

/// A `RepaintBoundary` around [`RedAndBlueSquares`], the renderer that
/// draws its frames, and a second renderer that draws the same squares with
/// no boundary around them.
struct SquaresScene {
    boundary: crate::composites::RepaintBoundaryElement,
    renderer: UnifiedRenderer,
    reference: UnifiedRenderer,
    errors: crate::graphics::GpuErrorCount,
}

/// What one frame of a [`SquaresScene`] recorded, drew and left retained.
struct SquaresFrame {
    /// The slice the boundary recorded.
    slice: crate::render::BoundarySlice,
    /// What the frame shows at [`CAPTURED_SPOT`] and at [`CURRENT_SPOT`]:
    /// inside the red and inside the blue square when the boundary stands
    /// at the origin.
    spots: (Paint, Paint),
    /// The frame's pixels.
    rgba: Vec<u8>,
    /// Where the frame differs from the same squares drawn with no
    /// boundary around them, if it does.
    difference: Option<String>,
    /// How many populations the renderer has retained so far.
    populations: u64,
    /// Whether the renderer holds retained geometry for the boundary after
    /// the frame.
    retained: bool,
}

impl SquaresScene {
    /// A scene whose renderer populates whatever it is offered.
    fn new(fixture: &test_gpu_fixture::TestGpuFixture) -> Self {
        // The reference first: `renderer_with_error_counter` installs the
        // device's error handler, and the scene's renderer must keep it.
        let reference = reference_renderer(fixture);
        let (mut renderer, errors) = renderer_with_error_counter(fixture);
        renderer.set_population_budget(std::time::Duration::MAX);
        Self {
            boundary: crate::composites::RepaintBoundaryElement::for_test(
                crate::component::ElementNode::new(RedAndBlueSquares::new()),
            ),
            renderer,
            reference,
            errors,
        }
    }

    /// Record the boundary under `clip` and `transform`, and render it.
    fn frame(
        &mut self,
        fixture: &test_gpu_fixture::TestGpuFixture,
        clip: Option<crate::layout::Rect>,
        transform: crate::layout::Transform2D,
    ) -> SquaresFrame {
        let recorded = record_squares(&self.boundary, clip, transform);
        let &[slice] = recorded.boundary_slices() else {
            panic!(
                "the boundary records one slice; got {:?}",
                recorded.boundary_slices()
            );
        };
        let bare = record_squares(&RedAndBlueSquares::new(), clip, transform);
        assert!(bare.boundary_slices().is_empty());
        let rgba = render_recorded_frame(fixture, &mut self.renderer, &recorded);
        let want = render_recorded_frame(fixture, &mut self.reference, &bare);
        SquaresFrame {
            slice,
            spots: body_spots(&rgba),
            difference: frame_difference(&rgba, &want),
            rgba,
            populations: self.renderer.boundary_populations,
            retained: self
                .renderer
                .boundary_geometry_cache
                .contains_key(&slice.boundary_id),
        }
    }

    /// [`Self::frame`] with the boundary at the origin.
    fn frame_under(
        &mut self,
        fixture: &test_gpu_fixture::TestGpuFixture,
        clip: Option<crate::layout::Rect>,
    ) -> SquaresFrame {
        self.frame(fixture, clip, crate::layout::Transform2D::IDENTITY)
    }

    fn assert_no_gpu_errors(&self, context: &str) {
        assert_eq!(self.errors.get(), 0, "{context}");
    }
}

/// PF-17 (Codex R8-1): a retained entry holds what was inside the ancestor
/// clip of the frame that populated it. `RenderContext::add` drops a
/// primitive that lies outside the open clip, so a cache-hit slice recorded
/// under a narrower clip has a smaller body than its capture, and the
/// population stores that clip as the scissor of every segment. The capture
/// stays valid when the clip widens again (it was made under the wide
/// clip), so the capture id does not change: the entry must not be replayed
/// under a clip its population did not cover.
///
/// The sequence: captured with both squares in view; a narrower clip hides
/// the blue one, and the first cache hit populates what is left; the clip
/// widens again.
#[test]
fn a_boundary_populated_under_a_clip_shows_what_the_clip_hid_once_it_widens() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    // The clip goes away altogether, or it grows back to the clip the
    // boundary was captured under. The narrow clip in between hides the
    // blue square; one of them reaches off screen to the left and above,
    // where its edges are negative like the "no clip" sentinel's.
    let off_screen = crate::layout::Rect::from_xywh(-50.0, -40.0, 130.0, 80.0);
    for (label, wide, narrow) in [
        ("no clip", None, CLIP_OVER_RED),
        (
            "the clip of the capture",
            Some(CLIP_OVER_BOTH),
            CLIP_OVER_RED,
        ),
        (
            "no clip, after one that reaches off screen",
            None,
            off_screen,
        ),
    ] {
        let mut scene = SquaresScene::new(&fixture);

        // A capture is not a cache hit: nothing is populated.
        let captured = scene.frame_under(&fixture, wide);
        assert!(!captured.slice.cache_hit, "{label}");
        assert_eq!(captured.spots, (Paint::Red, Paint::Blue), "{label}");
        assert_eq!(captured.populations, 0, "{label}");

        let narrowed = scene.frame_under(&fixture, Some(narrow));
        assert!(narrowed.slice.cache_hit, "{label}");
        assert_eq!(narrowed.slice.capture_id, captured.slice.capture_id);
        assert_eq!(narrowed.spots, (Paint::Red, Paint::Neither), "{label}");
        assert_eq!(narrowed.difference, None, "{label}: under the narrow clip");
        assert_eq!(narrowed.populations, 1, "{label}: the first hit populates");

        let widened = scene.frame_under(&fixture, wide);
        assert!(widened.slice.cache_hit, "{label}");
        assert_eq!(widened.slice.capture_id, captured.slice.capture_id);
        assert_eq!(
            widened.spots,
            (Paint::Red, Paint::Blue),
            "{label}: the blue square is back in view"
        );
        assert_eq!(widened.difference, None, "{label}: the clip is wide again");
        assert_eq!(
            widened.populations, 2,
            "{label}: populated again, from the whole body"
        );

        // From here on the entry covers the clip: replays.
        for replay in 0..3 {
            let replayed = scene.frame_under(&fixture, wide);
            assert_eq!(replayed.spots, (Paint::Red, Paint::Blue), "{label}");
            assert_eq!(replayed.difference, None, "{label}: replay {replay}");
            assert_eq!(replayed.populations, 2, "{label}: replay {replay}");
        }
        scene.assert_no_gpu_errors(label);
    }
}

/// PF-17, the direction that must stay a replay: an entry populated with
/// no clip, or under a wide one, holds everything a narrower clip can show.
/// A collapsing panel, and the same panel expanding again, replay the
/// boundary inside it on every frame; nothing is populated a second time.
#[test]
fn a_clip_inside_the_populated_one_replays_without_repopulating() {
    use crate::layout::Rect;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    for (label, populated_under) in [
        ("populated with no clip", None),
        ("populated under a clip", Some(CLIP_OVER_BOTH)),
    ] {
        let mut scene = SquaresScene::new(&fixture);
        let captured = scene.frame_under(&fixture, populated_under);
        assert!(!captured.slice.cache_hit, "{label}");
        let populated = scene.frame_under(&fixture, populated_under);
        assert!(populated.slice.cache_hit, "{label}");
        assert_eq!(populated.populations, 1, "{label}");

        let sliver = Rect::from_xywh(0.0, 0.0, 30.0, 40.0);
        for (clip, shows) in [
            (Some(CLIP_OVER_RED), (Paint::Red, Paint::Neither)),
            (Some(sliver), (Paint::Red, Paint::Neither)),
            (Some(CLIP_OVER_RED), (Paint::Red, Paint::Neither)),
            (Some(CLIP_OVER_BOTH), (Paint::Red, Paint::Blue)),
            (populated_under, (Paint::Red, Paint::Blue)),
        ] {
            let frame = scene.frame_under(&fixture, clip);
            assert!(frame.slice.cache_hit, "{label}, {clip:?}");
            assert_eq!(frame.slice.capture_id, captured.slice.capture_id);
            assert_eq!(frame.spots, shows, "{label}, {clip:?}");
            assert_eq!(frame.difference, None, "{label}, {clip:?}");
            assert_eq!(
                frame.populations, 1,
                "{label}, {clip:?}: a replay of the one population"
            );
        }
        scene.assert_no_gpu_errors(label);
    }
}

/// PF-17: a clip that does not change is covered by the population made
/// under it. One population, then replays (and, from the third hit on, the
/// raster snapshot made from them).
#[test]
fn a_steady_clip_replays_without_repopulating() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let mut scene = SquaresScene::new(&fixture);
    let captured = scene.frame_under(&fixture, Some(CLIP_OVER_RED));
    assert!(!captured.slice.cache_hit);
    for hit in 0..8 {
        let frame = scene.frame_under(&fixture, Some(CLIP_OVER_RED));
        assert!(frame.slice.cache_hit, "hit {hit}");
        assert_eq!(frame.spots, (Paint::Red, Paint::Neither), "hit {hit}");
        assert_eq!(frame.difference, None, "hit {hit}");
        assert_eq!(frame.populations, 1, "hit {hit}: populated once");
    }
    scene.assert_no_gpu_errors("a steady clip");
}

/// PF-17, sibling question 1: nothing culls or clamps by the VIEWPORT when
/// a root-level slice is populated. A boundary populated while its blue
/// square is outside the viewport, and then moved into view by a pure
/// translation, is a cache hit of the same capture under a `replay_delta`:
/// the retained entry must hold the whole body.
#[test]
fn a_boundary_populated_partly_outside_the_viewport_is_whole_once_it_moves_into_view() {
    use crate::layout::Transform2D;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let width = DRIFT_VIEWPORT.0;
    let mut scene = SquaresScene::new(&fixture);
    // The red square at x 150..190, the blue one at 250..290: the viewport
    // ends at 200.
    let out = Transform2D::translate(150.0, 0.0);
    let captured = scene.frame(&fixture, None, out);
    assert!(!captured.slice.cache_hit);
    let populated = scene.frame(&fixture, None, out);
    assert!(populated.slice.cache_hit && populated.slice.replay_delta.is_none());
    assert_eq!(populated.populations, 1);
    assert_eq!(paint_at(&populated.rgba, width, 170, 20), Paint::Red);
    assert_eq!(populated.difference, None, "populated half out of view");

    for (x, red_at, blue_at) in [(0.0, 20, 120), (40.0, 60, 160), (-10.0, 10, 110)] {
        let moved = scene.frame(&fixture, None, Transform2D::translate(x, 0.0));
        assert!(moved.slice.cache_hit, "at {x}");
        assert_eq!(moved.slice.capture_id, captured.slice.capture_id);
        assert!(moved.slice.replay_delta.is_some(), "at {x}");
        assert_eq!(
            (
                paint_at(&moved.rgba, width, red_at, 20),
                paint_at(&moved.rgba, width, blue_at, 20)
            ),
            (Paint::Red, Paint::Blue),
            "at {x}: both squares are in view"
        );
        assert_eq!(moved.difference, None, "at {x}");
        assert_eq!(
            moved.populations, 1,
            "at {x}: a replay of the one population"
        );
    }
    scene.assert_no_gpu_errors("moved into view");
}

/// PF-17, sibling question 2: a clip that widens on every frame, over a
/// boundary whose population the gate admits on some frames and defers on
/// others. Every frame shows what the clip shows. An entry populated under
/// an earlier, narrower clip is never replayed: it is dropped, and the
/// slice is populated again only when the gate admits it. There is one
/// population per admitted frame and none besides.
#[test]
fn a_clip_that_widens_every_frame_is_drawn_right_whatever_the_gate_admits() {
    use std::time::Duration;

    use crate::layout::Rect;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    // Part of the red square, all of it, part of the blue one too, both.
    let widths = [30.0, 60.0, 110.0, 150.0];
    for (label, admits) in [
        ("nothing admitted", [false; 4]),
        ("everything admitted", [true; 4]),
        ("admitted, deferred, ...", [true, false, true, false]),
        ("deferred, admitted, ...", [false, true, false, true]),
    ] {
        let mut scene = SquaresScene::new(&fixture);
        let captured = scene.frame_under(&fixture, None);
        assert!(!captured.slice.cache_hit, "{label}");

        let mut populations = 0;
        for (width, admitted) in widths.into_iter().zip(admits) {
            scene.renderer.set_population_budget(if admitted {
                Duration::MAX
            } else {
                Duration::ZERO
            });
            let clip = Rect::from_xywh(0.0, 0.0, width, 40.0);
            let frame = scene.frame_under(&fixture, Some(clip));
            assert!(frame.slice.cache_hit, "{label}, {width} px");
            assert_eq!(frame.slice.capture_id, captured.slice.capture_id);
            assert_eq!(frame.difference, None, "{label}, {width} px");
            populations += u64::from(admitted);
            assert_eq!(
                frame.populations, populations,
                "{label}, {width} px: one population per admitted frame"
            );
            assert_eq!(
                frame.retained, admitted,
                "{label}, {width} px: an entry of a narrower clip is dropped, \
                 whether or not the frame may populate again"
            );
        }

        // The clip holds: one population if the last frame's was deferred,
        // then replays.
        scene.renderer.set_population_budget(Duration::MAX);
        populations += u64::from(!admits[3]);
        let widest = Rect::from_xywh(0.0, 0.0, widths[3], 40.0);
        for held in 0..3 {
            let frame = scene.frame_under(&fixture, Some(widest));
            assert_eq!(frame.spots, (Paint::Red, Paint::Blue), "{label}");
            assert_eq!(frame.difference, None, "{label}: held, frame {held}");
            assert_eq!(
                frame.populations, populations,
                "{label}: held, frame {held}"
            );
        }
        scene.assert_no_gpu_errors(label);
    }
}

/// PF-17: what "covers" means. An entry populated with no clip holds the
/// whole body; one populated under a clip holds what a clip inside that one
/// can show; no clip at all is covered only by no clip at all.
#[test]
fn a_population_clip_covers_the_clips_inside_it() {
    use boundary_slice::clip_covers;

    let unclipped = UnifiedVertex::NO_CLIP;
    let clip = [10.0, 20.0, 110.0, 60.0];
    assert!(clip_covers(unclipped, unclipped));
    assert!(clip_covers(unclipped, clip));
    assert!(!clip_covers(clip, unclipped));
    assert!(clip_covers(clip, clip), "the same clip");
    assert!(clip_covers(clip, [20.0, 30.0, 100.0, 50.0]), "inside");
    for outside in [
        [9.0, 20.0, 110.0, 60.0],
        [10.0, 19.0, 110.0, 60.0],
        [10.0, 20.0, 111.0, 60.0],
        [10.0, 20.0, 110.0, 61.0],
        [200.0, 20.0, 300.0, 60.0],
    ] {
        assert!(!clip_covers(clip, outside), "{outside:?} leaves the clip");
    }
    // A clip that reaches off screen is a clip all the same: its left and
    // top may be negative, its bottom may not.
    let off_screen = [-50.0, -40.0, 110.0, 60.0];
    assert!(clip_covers(off_screen, clip));
    assert!(!clip_covers(clip, off_screen));
    assert!(
        !clip_covers(off_screen, unclipped),
        "the sentinel's edges lie inside this clip; it is no clip all the same"
    );
}

// ---------- PF-17, producer side: a capture is not cut to the window ----------

/// A child for the window tests: one 40x40 blue rect at the element's
/// origin.
struct BlueSquare(crate::interaction::ElementId, crate::component::DirtyFlags);

impl crate::component::Element for BlueSquare {
    fn layout(
        &mut self,
        _: crate::layout::BoxConstraints,
        _: &mut crate::component::LayoutCtx,
    ) -> Size {
        Size::new(40.0, 40.0)
    }

    fn render(&self, ctx: &mut crate::render::RenderContext, _: Size) {
        ctx.fill_rect(
            crate::layout::Rect::from_xywh(0.0, 0.0, 40.0, 40.0),
            crate::style::Color::BLUE,
        );
    }

    fn element_id(&self) -> crate::interaction::ElementId {
        self.0
    }

    fn dirty_flags(&self) -> crate::component::DirtyFlags {
        self.1
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::DirtyFlags> {
        Some(&mut self.1)
    }
}

/// A boundary child that draws as a container does. It paints a 40x40 red
/// rect at its origin, and it has a [`BlueSquare`] child `child_x` px to
/// the right that it draws through `Element::render_culled`: a child that
/// lies outside the recorder's viewport is not rendered at all. With the
/// child at [`Self::CHILD_X`], the same pixels as [`RedAndBlueSquares`]
/// when both are in view.
struct RedSquareWithBlueChild {
    id: crate::interaction::ElementId,
    dirty: crate::component::DirtyFlags,
    child: BlueSquare,
    child_x: f32,
}

impl RedSquareWithBlueChild {
    const CHILD_X: f32 = 100.0;

    fn with_child_at(child_x: f32) -> Self {
        Self {
            id: crate::interaction::ElementId::new(),
            dirty: crate::component::DirtyFlags::default(),
            child: BlueSquare(
                crate::interaction::ElementId::new(),
                crate::component::DirtyFlags::default(),
            ),
            child_x,
        }
    }
}

impl crate::component::Element for RedSquareWithBlueChild {
    fn layout(
        &mut self,
        _: crate::layout::BoxConstraints,
        _: &mut crate::component::LayoutCtx,
    ) -> Size {
        SQUARES_SIZE
    }

    fn render(&self, ctx: &mut crate::render::RenderContext, _: Size) {
        use crate::layout::{Rect, Transform2D};

        ctx.fill_rect(
            Rect::from_xywh(0.0, 0.0, 40.0, 40.0),
            crate::style::Color::RED,
        );
        ctx.with_transform(Transform2D::translate(self.child_x, 0.0), |inner| {
            self.child.render_culled(inner, Size::new(40.0, 40.0));
        });
    }

    fn element_id(&self) -> crate::interaction::ElementId {
        self.id
    }

    fn dirty_flags(&self) -> crate::component::DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::DirtyFlags> {
        Some(&mut self.dirty)
    }
}

/// Record `element` at `x` as one frame of a window `width` px wide and as
/// high as [`DRIFT_VIEWPORT`], the way the live `ViewContainer` records a
/// frame: the recorder's viewport is the window, with the default margin
/// around it.
fn record_in_window(
    element: &dyn crate::component::Element,
    width: u32,
    x: f32,
) -> crate::render::RenderContext {
    use crate::layout::{Rect, Transform2D, Viewport};

    let window = Rect::from_xywh(0.0, 0.0, width as f32, DRIFT_VIEWPORT.1 as f32);
    let mut ctx = crate::render::RenderContext::with_viewport(Viewport::new(window));
    ctx.with_transform(Transform2D::translate(x, 0.0), |inner| {
        element.render(inner, SQUARES_SIZE);
    });
    ctx
}

/// Render what `ctx` recorded into a target `width` px wide and as high as
/// [`DRIFT_VIEWPORT`], and return its pixels.
fn render_recorded_frame_at_width(
    fixture: &test_gpu_fixture::TestGpuFixture,
    renderer: &mut UnifiedRenderer,
    ctx: &crate::render::RenderContext,
    width: u32,
) -> Vec<u8> {
    let height = DRIFT_VIEWPORT.1;
    let (texture, view) = scissor_test_target(fixture, width, height);
    render_scissor_test_frame(
        fixture,
        renderer,
        &texture,
        &view,
        ctx.primitives(),
        ctx.boundary_slices(),
        Size::new(width as f32, height as f32),
    );
    read_target_rgba(fixture, &texture, width, height)
}

/// A `RepaintBoundary` around a [`RedSquareWithBlueChild`] in a window, the
/// renderer that draws its frames, and a second renderer that draws the
/// same element with no boundary around it.
struct WindowScene {
    boundary: crate::composites::RepaintBoundaryElement,
    /// Where the blue child stands in the boundary.
    child_x: f32,
    renderer: UnifiedRenderer,
    reference: UnifiedRenderer,
    errors: crate::graphics::GpuErrorCount,
}

/// What one frame of a [`WindowScene`] recorded and drew.
struct WindowFrame {
    /// The slice the boundary recorded.
    slice: crate::render::BoundarySlice,
    /// The frame's pixels.
    rgba: Vec<u8>,
    /// Where the frame differs from the same element drawn with no
    /// boundary around it, if it does.
    difference: Option<String>,
    /// How many populations the renderer has retained so far.
    populations: u64,
    /// How many elements the recorder's viewport culled when the element
    /// was drawn with no boundary around it.
    culled_without_a_boundary: u32,
}

impl WindowScene {
    /// A scene whose renderer populates whatever it is offered, with the
    /// blue child 100 px to the right of the red square.
    fn new(fixture: &test_gpu_fixture::TestGpuFixture) -> Self {
        Self::with_child_at(fixture, RedSquareWithBlueChild::CHILD_X)
    }

    /// [`Self::new`] with the blue child `child_x` px to the right.
    fn with_child_at(fixture: &test_gpu_fixture::TestGpuFixture, child_x: f32) -> Self {
        // The reference first: `renderer_with_error_counter` installs the
        // device's error handler, and the scene's renderer must keep it.
        let reference = reference_renderer(fixture);
        let (mut renderer, errors) = renderer_with_error_counter(fixture);
        renderer.set_population_budget(std::time::Duration::MAX);
        Self {
            boundary: crate::composites::RepaintBoundaryElement::for_test(
                crate::component::ElementNode::new(RedSquareWithBlueChild::with_child_at(child_x)),
            ),
            child_x,
            renderer,
            reference,
            errors,
        }
    }

    /// Record the boundary at `x` in a window `width` px wide, and render
    /// the frame.
    fn frame(
        &mut self,
        fixture: &test_gpu_fixture::TestGpuFixture,
        width: u32,
        x: f32,
    ) -> WindowFrame {
        let recorded = record_in_window(&self.boundary, width, x);
        let &[slice] = recorded.boundary_slices() else {
            panic!(
                "the boundary records one slice; got {:?}",
                recorded.boundary_slices()
            );
        };
        let bare = record_in_window(
            &RedSquareWithBlueChild::with_child_at(self.child_x),
            width,
            x,
        );
        assert!(bare.boundary_slices().is_empty());
        let rgba = render_recorded_frame_at_width(fixture, &mut self.renderer, &recorded, width);
        let want = render_recorded_frame_at_width(fixture, &mut self.reference, &bare, width);
        WindowFrame {
            slice,
            difference: frame_difference_at_width(&rgba, &want, width),
            rgba,
            populations: self.renderer.boundary_populations,
            culled_without_a_boundary: bare.cull_stats().culled_elements,
        }
    }

    /// The frames that start both tests below: the boundary is captured in
    /// a 200 px window with its red square at x 160..200 and its blue child
    /// at 260..300, past the window and the recorder's margin around it.
    /// The second frame is the first cache hit, which populates.
    fn capture_with_the_child_outside_the_window(
        &mut self,
        fixture: &test_gpu_fixture::TestGpuFixture,
    ) -> WindowFrame {
        let captured = self.frame(fixture, 200, 160.0);
        assert!(!captured.slice.cache_hit);
        assert_eq!(
            captured.culled_without_a_boundary, 1,
            "the blue child lies outside the recorder's viewport: a test \
             that does not have that is vacuous"
        );
        assert_eq!(paint_at(&captured.rgba, 200, 180, 20), Paint::Red);
        assert_eq!(captured.difference, None, "captured");

        let populated = self.frame(fixture, 200, 160.0);
        assert!(populated.slice.cache_hit && populated.slice.replay_delta.is_none());
        assert_eq!(populated.slice.capture_id, captured.slice.capture_id);
        assert_eq!(populated.populations, 1, "the first hit populates");
        assert_eq!(populated.difference, None, "populated");
        captured
    }

    fn assert_no_gpu_errors(&self, context: &str) {
        assert_eq!(self.errors.get(), 0, "{context}");
    }
}

/// PF-17, the viewport sibling on the producer side. The live
/// `ViewContainer` gives the recorder the window as its viewport, and a
/// container skips a child that lies outside it (`Element::render_culled`).
/// A boundary's capture must not be cut that way, because nothing about the
/// window is part of what keeps a capture valid: a clean boundary that
/// slides into view is a cache hit of the same capture under a
/// `replay_delta`, and the child that was outside the window at the capture
/// would stay missing until the boundary happened to repaint (a drawer or a
/// toast that slides in from off the window).
///
/// The move stays the cheap replay it is: the same capture, one population.
#[test]
fn a_boundary_captured_partly_outside_the_window_is_whole_once_it_moves_into_view() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let width = DRIFT_VIEWPORT.0;
    let mut scene = WindowScene::new(&fixture);
    let captured = scene.capture_with_the_child_outside_the_window(&fixture);

    // Slid into view, moved on, and parked. The third of these hits makes
    // the raster snapshot, and the frames after it are composited from it.
    for (hit, x) in [0.0_f32, 40.0, -10.0, 0.0, 0.0, 0.0]
        .into_iter()
        .enumerate()
    {
        let moved = scene.frame(&fixture, width, x);
        assert!(moved.slice.cache_hit, "hit {hit} at {x}");
        assert_eq!(
            moved.slice.capture_id, captured.slice.capture_id,
            "hit {hit} at {x}: a move does not render the child again"
        );
        assert!(moved.slice.replay_delta.is_some(), "hit {hit} at {x}");
        let spot = |at: f32| paint_at(&moved.rgba, width, (x + at) as u32, 20);
        assert_eq!(
            (spot(20.0), spot(120.0)),
            (Paint::Red, Paint::Blue),
            "hit {hit} at {x}: both squares are in view"
        );
        assert_eq!(moved.difference, None, "hit {hit} at {x}");
        assert_eq!(
            moved.populations, 1,
            "hit {hit} at {x}: a replay of the one population"
        );
    }
    assert!(
        scene
            .renderer
            .boundary_raster_cache
            .contains(captured.slice.boundary_id),
        "the last frames were composited from the raster snapshot"
    );
    scene.assert_no_gpu_errors("moved into view");
}

/// The same boundary standing still while the window grows: no translation
/// at all. Another viewport is another cache version, so the renderer
/// drops what it retained and populates again from the slice, and that
/// slice is still a cache hit of the capture made in the narrow window. It
/// must hold the child the narrow window did not show.
#[test]
fn a_boundary_captured_partly_outside_the_window_is_whole_once_the_window_grows() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let mut scene = WindowScene::new(&fixture);
    let captured = scene.capture_with_the_child_outside_the_window(&fixture);

    // The window grows to 320 px: the blue child at 260..300 is in it.
    for frame in 0..5 {
        let grown = scene.frame(&fixture, 320, 160.0);
        assert!(grown.slice.cache_hit, "frame {frame}");
        assert_eq!(
            grown.slice.capture_id, captured.slice.capture_id,
            "frame {frame}: a resize does not render the child again"
        );
        assert!(grown.slice.replay_delta.is_none(), "frame {frame}");
        assert_eq!(
            (
                paint_at(&grown.rgba, 320, 180, 20),
                paint_at(&grown.rgba, 320, 280, 20)
            ),
            (Paint::Red, Paint::Blue),
            "frame {frame}: both squares are in the window"
        );
        assert_eq!(grown.difference, None, "frame {frame}");
        assert_eq!(
            grown.populations, 2,
            "frame {frame}: populated once more, under the new cache version"
        );
    }

    // And back to the narrow window, which shows what it showed.
    let shrunk = scene.frame(&fixture, 200, 160.0);
    assert!(shrunk.slice.cache_hit);
    assert_eq!(shrunk.slice.capture_id, captured.slice.capture_id);
    assert_eq!(paint_at(&shrunk.rgba, 200, 180, 20), Paint::Red);
    assert_eq!(shrunk.difference, None, "the window is narrow again");
    scene.assert_no_gpu_errors("the window grew");
}

/// What the capture and the snapshot limit come to together. A capture
/// holds a child however far outside the window it lies, so the paint
/// bounds of a boundary at rest can be larger than any raster snapshot
/// (see `a_boundary_too_large_for_a_snapshot_is_not_promoted`). The part of
/// it the window shows is drawn right on every frame all the same, the
/// frames past the promotion threshold too.
#[test]
fn a_boundary_with_a_child_far_outside_the_window_is_drawn_right_at_rest() {
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let width = DRIFT_VIEWPORT.0;
    for (label, child_x) in [
        ("far to the right", 100_000.0),
        ("far to the left", -100_000.0),
    ] {
        let mut scene = WindowScene::with_child_at(&fixture, child_x);
        let captured = scene.frame(&fixture, width, 0.0);
        assert!(!captured.slice.cache_hit, "{label}");
        assert_eq!(captured.culled_without_a_boundary, 1, "{label}");
        assert_eq!(captured.difference, None, "{label}: captured");

        for hit in 0..=u64::from(PROMOTION_THRESHOLD) + 3 {
            let frame = scene.frame(&fixture, width, 0.0);
            assert!(frame.slice.cache_hit, "{label}, hit {hit}");
            assert_eq!(frame.slice.capture_id, captured.slice.capture_id);
            assert_eq!(
                paint_at(&frame.rgba, width, 20, 20),
                Paint::Red,
                "{label}, hit {hit}"
            );
            assert_eq!(frame.difference, None, "{label}, hit {hit}");
            assert_eq!(frame.populations, 1, "{label}, hit {hit}");
        }
        assert!(
            !scene
                .renderer
                .boundary_raster_cache
                .contains(captured.slice.boundary_id),
            "{label}: the boundary's paint bounds are larger than a snapshot can be"
        );
        scene.assert_no_gpu_errors(label);
    }
}

// ---------- A boundary too large for a raster snapshot keeps replaying its geometry ----------

/// A raster snapshot is a scratch texture, and the pool has none larger
/// than `ScratchTexturePool::max_dimension` on a side: a request for more
/// is clamped to the pool's cap. A boundary whose paint bounds are larger
/// than that was snapshotted all the same, into a texture that holds only
/// the first part of it, and composited over the whole of its bounds with
/// texture coordinates that run past the texture's edge: what lay beyond
/// showed the edge texels for as long as the boundary stayed promoted. On
/// a device whose own limit is below the pool's cap the texture cannot be
/// created at all, and the frame is lost. Such a boundary is never
/// promoted. It keeps replaying its retained geometry, which is right at
/// any size.
///
/// A capture holds what lies outside the window too (the tests above), so
/// the window's size does not bound a boundary's paint bounds.
///
/// The body is a red square far off screen to the left and a blue one in
/// view; the paint bounds span both. A snapshot also holds the pixels the
/// body's antialiased edges colour past them, `GEOMETRY_REACH_PX` on each
/// side, so the largest body that fits is that much shorter than the
/// texture. Run on a device with the limits the live `GraphicsContext`
/// asks for, where the pool's cap is the lower one, and on the fixture's
/// own, where the device's limit is.
#[test]
fn a_boundary_too_large_for_a_snapshot_is_not_promoted() {
    use crate::layout::Rect;
    use crate::render::BoundaryCaptureId;
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;
    use crate::style::Color;

    let fixtures = [
        (
            "the limits of the live device",
            test_gpu_fixture::TestGpuFixture::try_new_with_limits(wgpu::Limits::default()),
        ),
        (
            "the lowest limits",
            test_gpu_fixture::TestGpuFixture::try_new(),
        ),
    ];
    for (device, fixture) in fixtures {
        let Some(fixture) = fixture else {
            eprintln!("skipping {device}: no wgpu adapter with them available");
            continue;
        };
        let device_limit = fixture.device.limits().max_texture_dimension_2d;
        // How long the body's snapshot is, as so many of the largest
        // snapshot side and so many pixels more; and whether that is its
        // width (the red square far to the left) or its height (far above).
        for (label, sides, wide, promoted) in [
            ("as wide as a snapshot can be", (1, 0), true, true),
            ("much wider than a snapshot can be", (3, 0), true, false),
            (
                "one pixel wider than a snapshot can be",
                (1, 1),
                true,
                false,
            ),
            ("as high as a snapshot can be", (1, 0), false, true),
            ("much higher than a snapshot can be", (3, 0), false, false),
            (
                "one pixel higher than a snapshot can be",
                (1, 1),
                false,
                false,
            ),
        ] {
            let label = format!("{device}, {label}");
            let mut reference = reference_renderer(&fixture);
            let (mut renderer, errors) = renderer_with_error_counter(&fixture);
            renderer.set_population_budget(std::time::Duration::MAX);
            let limit = renderer.scratch_textures.max_dimension();
            assert!(
                limit <= device_limit,
                "{label}: the device has no texture of {limit} px"
            );
            // The blue square ends at x = 140 and at y = 40.
            let long_side = (limit * sides.0 + sides.1) as f32
                - 2.0 * super::boundary_raster_cache::GEOMETRY_REACH_PX;
            let far = if wide {
                Rect::from_xywh(140.0 - long_side, 0.0, 40.0, 40.0)
            } else {
                Rect::from_xywh(100.0, 40.0 - long_side, 40.0, 40.0)
            };
            let id = crate::interaction::ElementId::next_unique();
            let body = vec![
                Primitive::filled_rect(far, Color::RED),
                Primitive::filled_rect(Rect::from_xywh(100.0, 0.0, 40.0, 40.0), Color::BLUE),
            ];
            let slice = hit_of_capture(id, BoundaryCaptureId::next(), body.len());
            let want = render_drift_frame(&fixture, &mut reference, &body, &[]);
            assert_eq!(body_spots(&want), (Paint::Neither, Paint::Blue), "{label}");

            // The population, the hits up to the threshold, and three
            // frames past it: composited from the snapshot when there is
            // one.
            for frame in 0..=u64::from(PROMOTION_THRESHOLD) + 3 {
                let rgba = render_drift_frame(&fixture, &mut renderer, &body, &[slice]);
                assert_eq!(
                    body_spots(&rgba),
                    (Paint::Neither, Paint::Blue),
                    "{label}, frame {frame}"
                );
                assert_eq!(
                    frame_difference(&rgba, &want),
                    None,
                    "{label}, frame {frame}"
                );
            }
            assert_eq!(
                renderer.boundary_raster_cache.contains(id),
                promoted,
                "{label}"
            );
            assert_eq!(
                renderer.boundary_geometry_cache[&id].raster_promoted, promoted,
                "{label}"
            );
            assert!(
                renderer.scratch_boundary_raster_capture_jobs.is_empty(),
                "{label}: no capture job is left queued"
            );
            assert_eq!(renderer.boundary_populations, 1, "{label}");
            assert_eq!(errors.get(), 0, "{label}");
        }
    }
}

/// Whether a boundary's snapshot fits a scratch texture is found once, by
/// the hit that reaches the promotion threshold. A boundary whose snapshot
/// does not fit replays its retained geometry from then on, and the hits
/// after it do not measure its body again. What a body draws past its paint
/// bounds is the stroke of its paths, and measuring that walks every
/// command of every stroked path in the body
/// ([`snapshot_bounds`](super::boundary_raster_cache::snapshot_bounds)).
///
/// One body is a path stroked one pixel wide with a miter join, whose paint
/// bounds (its points') give a snapshot as wide as a scratch texture, and
/// whose stroke, which a miter carries up to `miter_limit` stroke widths
/// from a point, does not fit: it is measured once. The other is a rect one
/// pixel wider than a snapshot can be, which is not measured at all: what a
/// body draws is never smaller than its paint bounds.
#[test]
fn a_boundary_too_large_for_a_snapshot_is_measured_once() {
    use super::boundary_raster_cache::{GEOMETRY_REACH_PX, snapshot_bounds, snapshot_fits};
    use crate::layout::{Point, Rect};
    use crate::render::BoundaryCaptureId;
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;
    use crate::render::primitives::{PathCommand, PathPrimitive};
    use crate::style::{Color, Stroke};

    type Body = fn(f32) -> Vec<Primitive>;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    // Each body begins at x = 20, and `fitting` is the length of one whose
    // snapshot is as wide as a scratch texture: at one physical pixel to the
    // logical one it runs from pixel 18 to the reach past its right edge.
    let stroked_path: Body = |fitting| {
        vec![Primitive::Path(
            PathPrimitive::new(vec![
                PathCommand::MoveTo(Point::new(20.0, 10.0)),
                PathCommand::LineTo(Point::new(20.0 + fitting, 10.0)),
                PathCommand::LineTo(Point::new(20.0 + fitting, 20.0)),
            ])
            .stroke(Stroke::new(Color::RED, 1.0)),
        )]
    };
    let wide_rect: Body = |fitting| {
        vec![Primitive::filled_rect(
            Rect::from_xywh(20.0, 10.0, fitting + 1.0, 10.0),
            Color::RED,
        )]
    };
    for (label, body, measures) in [
        ("a path whose stroke does not fit", stroked_path, 1),
        ("a rect whose paint bounds do not fit", wide_rect, 0),
    ] {
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(std::time::Duration::MAX);
        let limit = renderer.scratch_textures.max_dimension();
        let body = body(limit as f32 - 2.0 * GEOMETRY_REACH_PX);
        let paint_bounds =
            super::paint_bounds_of_primitives(&body, None).expect("the body has bounds");
        assert_eq!(
            (
                snapshot_fits(paint_bounds, 1.0, limit),
                snapshot_fits(snapshot_bounds(&body, paint_bounds), 1.0, limit),
            ),
            (measures == 1, false),
            "{label}: whether its paint bounds and what it draws fit a snapshot"
        );

        let id = crate::interaction::ElementId::next_unique();
        let slice = hit_of_capture(id, BoundaryCaptureId::next(), body.len());
        // The population, the hits up to the threshold, and ten past it.
        for frame in 0..=u64::from(PROMOTION_THRESHOLD) + 10 {
            render_drift_frame(&fixture, &mut renderer, &body, &[slice]);
            let measured = if frame < u64::from(PROMOTION_THRESHOLD) {
                0
            } else {
                measures
            };
            assert_eq!(
                renderer.boundary_snapshot_measures, measured,
                "{label}, frame {frame}"
            );
        }
        assert!(
            !renderer.boundary_geometry_cache[&id].raster_promoted,
            "{label}"
        );
        assert_eq!(renderer.boundary_raster_captures, 0, "{label}");
        assert_eq!(renderer.boundary_populations, 1, "{label}");
        assert_eq!(errors.get(), 0, "{label}");
    }
}

// ---------- PF-18: a raster capture renders in the retained vertices' coordinates ----------

/// The pixels a [`DRIFT_VIEWPORT`] frame paints red: how many there are,
/// and their bounding box as inclusive `[left, top, right, bottom]`.
fn red_extent(rgba: &[u8]) -> Option<(usize, [u32; 4])> {
    let (width, height) = DRIFT_VIEWPORT;
    let mut extent: Option<(usize, [u32; 4])> = None;
    for y in 0..height {
        for x in 0..width {
            if paint_at(rgba, width, x, y) != Paint::Red {
                continue;
            }
            let (count, [left, top, right, bottom]) = extent.unwrap_or((0, [x, y, x, y]));
            extent = Some((
                count + 1,
                [left.min(x), top.min(y), right.max(x), bottom.max(y)],
            ));
        }
    }
    extent
}

/// PF-18 (Codex R8-2): a boundary reaches the promotion threshold on its
/// third consecutive cache hit, wherever it stands by then. Its retained
/// vertices sit where it was captured, and the hits move them with a
/// uniform. The raster capture must render them from where they sit: with
/// the boundary's current bounds as its origin, the snapshot is rendered
/// `replay_delta` away from the content, empty when the boundary has moved
/// by more than its size and shifted otherwise, and every frame composited
/// from it shows that.
///
/// The boundary is one 40x40 red rect captured at the origin. Hit 2 (the
/// third) captures the snapshot, hit 3 is the first frame composited from
/// it, and the last hit moves the promoted boundary once more.
#[test]
fn a_boundary_promoted_while_displaced_is_composited_where_it_is() {
    use crate::layout::Transform2D;
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let whole_rect_at = |x: u32| Some((40 * 40, [x, 0, x + 39, 39]));
    for (label, places) in [
        ("still moving", [100, 110, 120, 130, 140, 60]),
        ("moved once and parked", [20, 20, 20, 20, 20, 60]),
    ] {
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(std::time::Duration::MAX);
        let id = crate::interaction::ElementId::next_unique();
        let (primitives, slice) = drifting_rects_boundary(id, 1, None);

        let rgba = render_drift_frame(
            &fixture,
            &mut renderer,
            &primitives,
            std::slice::from_ref(&slice),
        );
        assert_eq!(red_extent(&rgba), whole_rect_at(0), "{label}: populated");

        for (hit, x) in places.into_iter().enumerate() {
            let moved = drifted(slice, Transform2D::translate(x as f32, 0.0));
            let rgba = render_drift_frame(
                &fixture,
                &mut renderer,
                &primitives,
                std::slice::from_ref(&moved),
            );
            let promoted = hit + 1 >= usize::from(PROMOTION_THRESHOLD);
            assert_eq!(
                renderer.boundary_raster_cache.contains(id),
                promoted,
                "{label}, hit {hit}: the third hit captures the snapshot"
            );
            assert_eq!(
                red_extent(&rgba),
                whole_rect_at(x),
                "{label}, hit {hit}: the rect at x = {x}, {}",
                if hit >= usize::from(PROMOTION_THRESHOLD) {
                    "composited from the snapshot"
                } else {
                    "replayed from retained geometry"
                }
            );
        }

        let snapshot = renderer
            .boundary_raster_cache
            .get(id)
            .expect("the boundary was promoted");
        assert_eq!(
            snapshot.used_size,
            (44, 44),
            "{label}: the snapshot is the boundary's paint bounds and the \
             geometry's reach past them on each side"
        );
        assert_eq!(renderer.boundary_populations, 1, "{label}");
        assert_eq!(errors.get(), 0);
    }
}

/// PF-18 at two physical pixels to the logical one. The capture's origin
/// and the snapshot's size are both taken from the capture-space paint
/// bounds in physical pixels, so every length doubles: the 40x40 rect makes
/// an 80x80 snapshot with the geometry's reach on each side, and a move by
/// `x` logical pixels is one by `2 * x` on the target. The rect is captured
/// away from the origin, at (10, 5), so that the capture's origin has a
/// scale to get wrong.
///
/// The third case moves the promoted boundary back to where it was
/// captured, which its producer reports as a hit with no `replay_delta` at
/// all. Its paint bounds have moved and its body has not, so the snapshot
/// is kept: every composited frame is drawn from the one that the third
/// hit made.
#[test]
fn a_boundary_promoted_while_displaced_is_composited_where_it_is_at_scale_two() {
    use crate::layout::{Rect, Transform2D};
    use crate::render::BoundaryCaptureId;
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (width, height) = DRIFT_VIEWPORT;
    // The rect when the boundary has moved by `x` logical pixels: 80x80
    // physical pixels from (2 * (10 + x), 2 * 5).
    let whole_rect_moved_by = |x: u32| {
        let left = 2 * (10 + x);
        Some((80 * 80, [left, 10, left + 79, 89]))
    };
    for (label, places) in [
        ("still moving", [40_u32, 45, 50, 20, 15, 5]),
        ("moved once and parked", [10, 10, 10, 10, 10, 30]),
        (
            "parked, then back where it was captured",
            [10, 10, 10, 10, 0, 0],
        ),
    ] {
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(std::time::Duration::MAX);
        let id = crate::interaction::ElementId::next_unique();
        let primitives = vec![Primitive::filled_rect(
            Rect::from_xywh(10.0, 5.0, 40.0, 40.0),
            Color::RED,
        )];
        let slice = hit_of_capture(id, BoundaryCaptureId::next(), 1);
        let render = |renderer: &mut UnifiedRenderer, slice: &crate::render::BoundarySlice| {
            let (texture, view) = scissor_test_target(&fixture, width, height);
            render_scissor_test_frame_at_scale(
                &fixture,
                renderer,
                &texture,
                &view,
                &primitives,
                std::slice::from_ref(slice),
                Size::new(width as f32, height as f32),
                2.0,
            );
            read_target_rgba(&fixture, &texture, width, height)
        };

        let rgba = render(&mut renderer, &slice);
        assert_eq!(
            red_extent(&rgba),
            whole_rect_moved_by(0),
            "{label}: populated"
        );

        let mut snapshot_made_in_frame = None;
        for (hit, x) in places.into_iter().enumerate() {
            let moved = if x == 0 {
                slice
            } else {
                drifted(slice, Transform2D::translate(x as f32, 0.0))
            };
            let rgba = render(&mut renderer, &moved);
            let promoted = hit + 1 >= usize::from(PROMOTION_THRESHOLD);
            assert_eq!(
                renderer.boundary_raster_cache.contains(id),
                promoted,
                "{label}, hit {hit}: the third hit captures the snapshot, and a \
                 move keeps it"
            );
            assert_eq!(
                red_extent(&rgba),
                whole_rect_moved_by(x),
                "{label}, hit {hit}: the rect moved by {x}, {}",
                if hit >= usize::from(PROMOTION_THRESHOLD) {
                    "composited from the snapshot"
                } else {
                    "replayed from retained geometry"
                }
            );
            if let Some(snapshot) = renderer.boundary_raster_cache.get(id) {
                assert_eq!(
                    *snapshot_made_in_frame.get_or_insert(snapshot.captured_frame),
                    snapshot.captured_frame,
                    "{label}, hit {hit}: the snapshot the third hit made, not \
                     one captured again"
                );
            }
        }

        let snapshot = renderer
            .boundary_raster_cache
            .get(id)
            .expect("the boundary was promoted");
        assert_eq!(
            snapshot.used_size,
            (84, 84),
            "{label}: the snapshot is the paint bounds in physical pixels and \
             the geometry's reach past them on each side"
        );
        assert_eq!(renderer.boundary_populations, 1, "{label}");
        assert_eq!(errors.get(), 0);
    }
}

// ---------- PF-23: a cache-version drift returns the retained GPU slots ----------

/// The bytes allocated in the boundary buffers a rect uses: the unified
/// vertex buffer and the index buffer.
fn allocated_boundary_bytes(renderer: &UnifiedRenderer) -> (usize, usize) {
    (
        renderer.boundary_buffers.unified.allocator.allocated(),
        renderer.boundary_buffers.index_allocator.allocated(),
    )
}

/// Render `primitives` with `slices` into a target of its own, `width` px
/// wide: another viewport than the frame before it had is another cache
/// version, as on every frame of a live resize.
fn render_frame_at_width(
    fixture: &test_gpu_fixture::TestGpuFixture,
    renderer: &mut UnifiedRenderer,
    primitives: &[Primitive],
    slices: &[crate::render::BoundarySlice],
    width: u32,
) {
    let (texture, view) = scissor_test_target(fixture, width, 100);
    render_scissor_test_frame(
        fixture,
        renderer,
        &texture,
        &view,
        primitives,
        slices,
        Size::new(width as f32, 100.0),
    );
}

/// PF-23: a drift of the cache version (viewport, scale, atlas generation)
/// drops every retained entry. Their GPU slots must go back to the
/// allocators with them: each frame of a live resize populates the visible
/// boundaries again, and slots that are never returned fill the buffers
/// until they have to grow, and then until they cannot.
#[test]
fn a_cache_version_drift_returns_the_retained_slots() {
    use crate::render::BoundaryCaptureId;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let id = crate::interaction::ElementId::next_unique();
    let body = one_rect_body(0.0, Color::RED);
    let slice = hit_of_capture(id, BoundaryCaptureId::next(), 1);

    render_frame_at_width(&fixture, &mut renderer, &body, &[slice], 200);
    let after_first = allocated_boundary_bytes(&renderer);
    assert!(
        after_first.0 > 0 && after_first.1 > 0,
        "the first frame populated the boundary: {after_first:?}"
    );
    let capacities = (
        renderer.boundary_buffers.unified.capacity_bytes,
        renderer.boundary_buffers.index_capacity_bytes,
    );

    for frame in 1..=32_u32 {
        render_frame_at_width(
            &fixture,
            &mut renderer,
            &body,
            &[slice],
            200 + frame % 2 * 8,
        );
        assert!(
            renderer.boundary_geometry_cache.contains_key(&id),
            "frame {frame}: populated again under the new cache version"
        );
        assert_eq!(
            allocated_boundary_bytes(&renderer),
            after_first,
            "frame {frame}: the drift returned the slots of the entry it dropped"
        );
    }
    assert_eq!(
        renderer.boundary_populations, 33,
        "one population per drift"
    );
    assert_eq!(
        (
            renderer.boundary_buffers.unified.capacity_bytes,
            renderer.boundary_buffers.index_capacity_bytes,
        ),
        capacities,
        "no buffer had to grow"
    );
    assert_eq!(errors.get(), 0);
}

/// PF-23, where the leak ends: with the buffers at their maximum size and
/// every slot taken by entries the drift drops, the next population finds
/// them exhausted unless the drift returned those slots. Exhaustion draws
/// the slice uncached and retains nothing.
#[test]
fn a_cache_version_drift_frees_full_buffers_for_the_next_population() {
    use crate::render::BoundaryCaptureId;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let id = crate::interaction::ElementId::next_unique();
    let body = one_rect_body(0.0, Color::RED);
    let slice = hit_of_capture(id, BoundaryCaptureId::next(), 1);

    render_frame_at_width(&fixture, &mut renderer, &body, &[slice], 200);
    assert!(renderer.boundary_geometry_cache.contains_key(&id));
    // Everything else in the buffers stands for the other entries of this
    // cache version.
    renderer.boundary_buffers.fill_for_test();

    for (frame, width) in [208, 200, 208].into_iter().enumerate() {
        render_frame_at_width(&fixture, &mut renderer, &body, &[slice], width);
        assert!(
            renderer.boundary_geometry_cache.contains_key(&id),
            "drift {frame}: the population found room, so the buffers were \
             not exhausted"
        );
    }
    assert_eq!(renderer.boundary_populations, 4);
    assert_eq!(errors.get(), 0);
}

// ---------- PF-24: a raster capture job goes with the frame that queued it ----------

/// PF-24: capture jobs are rendered at the start of the main pass. A frame
/// that holds one and then has no main pass must drop it, whichever way it
/// ends: with nothing to draw, or with a viewport without height. Left over,
/// it runs in a later frame, where the capture-id guard does not tell it
/// from a job of that frame: the entry it copied its segments from can be
/// gone and populated again under the same capture id, as after the
/// cache-version drift below. The job would then snapshot blocks that are
/// free or reused, at the old viewport's scale, and mark the entry populated
/// this frame as promoted.
///
/// The first frame holds nothing to draw, at the viewport the boundary was
/// populated under. Its entry stays, and nothing else that drops a job runs:
/// only the frame's own discard takes this one.
///
/// The second frame's viewport has no height. `render` cannot queue a job in
/// such a frame today. A job is queued by a hit of an entry of the frame's
/// cache version, and an entry of the version of a viewport without height
/// is never kept: the frame that populated it had no main pass either, so
/// nothing filled its blocks. So the job is queued here by a hit at the
/// threshold, offered by hand ahead of the frame; the test pins what the
/// discard is for. That frame draws the body with no slice around it: a
/// slice would be populated and dropped again with the frame, and an entry
/// that is dropped takes the boundary's job with it whatever the frame does
/// with the rest.
#[test]
fn a_raster_capture_job_does_not_outlive_a_frame_without_a_main_pass() {
    use crate::render::BoundaryCaptureId;
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let id = crate::interaction::ElementId::next_unique();
    let body = one_rect_body(0.0, Color::RED);
    let slice = hit_of_capture(id, BoundaryCaptureId::next(), 1);

    // The population, then the hits up to one short of the promotion
    // threshold.
    for _ in 0..PROMOTION_THRESHOLD {
        let rgba = render_drift_frame(&fixture, &mut renderer, &body, &[slice]);
        assert_eq!(body_spots(&rgba), (Paint::Red, Paint::Neither));
    }
    let (width, height) = DRIFT_VIEWPORT;
    let viewport = Size::new(width as f32, height as f32);
    let (texture, view) = scissor_test_target(&fixture, width, height);
    // The frames without a main pass: what each holds, its viewport, and
    // whether the boundary's entry is of its cache version.
    let frames: [(&str, &[Primitive], Size, bool); 2] = [
        ("a frame with nothing to draw", &[], viewport, true),
        (
            "a frame whose viewport has no height",
            &body,
            Size::new(width as f32, 0.0),
            false,
        ),
    ];
    for (frame, primitives, frame_viewport, entry_stays) in frames {
        // A hit at the threshold queues the capture job.
        assert!(offer_boundary(&mut renderer, &slice, &body, viewport));
        let entry = &renderer.boundary_geometry_cache[&id];
        assert_eq!(
            entry.consecutive_cache_hits, PROMOTION_THRESHOLD,
            "{frame}: the boundary is at the threshold, which queues a capture job"
        );
        assert_eq!(
            renderer.scratch_boundary_raster_capture_jobs.len(),
            1,
            "{frame}"
        );

        render_scissor_test_frame(
            &fixture,
            &mut renderer,
            &texture,
            &view,
            primitives,
            &[],
            frame_viewport,
        );
        assert_eq!(
            renderer.boundary_geometry_cache.contains_key(&id),
            entry_stays,
            "{frame}: the entry the job copied stays under its own cache version only"
        );
        assert!(
            renderer.scratch_boundary_raster_capture_jobs.is_empty(),
            "{frame}: the job went with the frame that could not render it"
        );
        assert!(
            !renderer.boundary_raster_cache.contains(id),
            "{frame}: no main pass rendered that job"
        );
    }

    // A frame with a viewport: another cache version, so the boundary is
    // populated again, under the same capture id.
    let rgba = render_drift_frame(&fixture, &mut renderer, &body, &[slice]);
    assert_eq!(body_spots(&rgba), (Paint::Red, Paint::Neither));
    let entry = &renderer.boundary_geometry_cache[&id];
    assert_eq!(entry.consecutive_cache_hits, 0, "populated this frame");
    assert!(
        !entry.raster_promoted && !renderer.boundary_raster_cache.contains(id),
        "no snapshot was made from the segments of the entry before this one"
    );
    assert_eq!(errors.get(), 0);
}

/// The other job a boundary queues for the main pass: a promoted boundary's
/// composite, which holds the snapshot's texture bind group and a uniform
/// bind group of its own. The main pass drops the frame's composite jobs
/// when it ends, and a frame without a main pass must drop them too.
///
/// `render` cannot queue one in such a frame today. A composite is queued
/// together with its batch, by an entry of the frame's cache version, and
/// a frame that has a batch and the viewport of that version runs its main
/// pass. So the job is queued by hand here, the way a hit of the promoted
/// boundary queues it; the test pins what the discard is for.
#[test]
fn a_raster_composite_job_does_not_outlive_a_frame_without_a_main_pass() {
    use crate::render::BoundaryCaptureId;
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let id = crate::interaction::ElementId::next_unique();
    let body = one_rect_body(0.0, Color::RED);
    let slice = hit_of_capture(id, BoundaryCaptureId::next(), 1);

    // The population, the hits up to the promotion threshold, and one
    // frame composited from the snapshot.
    for _ in 0..=u64::from(PROMOTION_THRESHOLD) + 1 {
        let rgba = render_drift_frame(&fixture, &mut renderer, &body, &[slice]);
        assert_eq!(body_spots(&rgba), (Paint::Red, Paint::Neither));
    }
    assert!(renderer.boundary_raster_cache.contains(id), "promoted");
    assert!(
        renderer.scratch_boundary_raster_composite_jobs.is_empty(),
        "a main pass drops the composite jobs it drew"
    );

    let (width, height) = DRIFT_VIEWPORT;
    let mut batches = Vec::new();
    assert!(renderer.emit_raster_cache_composite(
        &slice,
        [0.0, 0.0],
        UnifiedVertex::NO_CLIP,
        Size::new(width as f32, height as f32),
        &mut batches,
    ));
    assert_eq!(renderer.scratch_boundary_raster_composite_jobs.len(), 1);

    // A frame without a main pass: its viewport has no height.
    let (texture, view) = scissor_test_target(&fixture, width, height);
    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &body,
        &[slice],
        Size::new(width as f32, 0.0),
    );
    assert!(
        renderer.scratch_boundary_raster_composite_jobs.is_empty(),
        "the job went with the frame that could not draw it"
    );
    assert_eq!(errors.get(), 0);
}

// ---------- A raster capture job goes with the entry it copied ----------

/// A capture job copies the segments of the entry whose hit queued it, and
/// the capture pass draws them from the boundary buffers at the start of
/// the frame's main pass. An entry dropped before then takes the job with
/// it, and the capture id cannot tell that it went: a second slice of the
/// same capture, in the same frame and under a clip the entry does not
/// cover (PF-17), drops the entry and populates the boundary again, in
/// other blocks under the same id. The job would draw the segments of the
/// entry that went from the blocks of the one that came and mark that one
/// promoted: a picture of the narrow body, stretched from the next frame on
/// over the bounds of the wide one.
#[test]
fn a_raster_capture_job_does_not_outlive_the_entry_it_copied() {
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;
    use crate::render::primitives::GroupPrimitive;
    use crate::render::{BoundaryCaptureId, BoundarySlice};
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let id = crate::interaction::ElementId::next_unique();
    let capture_id = BoundaryCaptureId::next();
    // The boundary's slice as it is recorded under a clip around its red
    // square, and under one around both squares: the primitives that reach
    // into the clip, inside a group that carries it.
    let red = one_rect_body(0.0, Color::RED);
    let mut both = red.clone();
    both.extend(one_rect_body(100.0, Color::BLUE));
    let narrow = Primitive::Group(GroupPrimitive::with_primitives(red).clip(CLIP_OVER_RED));
    let wide = Primitive::Group(GroupPrimitive::with_primitives(both).clip(CLIP_OVER_BOTH));
    let slice_at = |index: usize| BoundarySlice {
        boundary_id: id,
        capture_id,
        start: index,
        end: index + 1,
        cache_hit: true,
        replay_delta: None,
    };

    // The population under the narrow clip, then the hits up to one short
    // of the promotion threshold.
    let narrow_frame = [narrow.clone()];
    for _ in 0..PROMOTION_THRESHOLD {
        let rgba = render_drift_frame(&fixture, &mut renderer, &narrow_frame, &[slice_at(0)]);
        assert_eq!(body_spots(&rgba), (Paint::Red, Paint::Neither));
    }
    assert_eq!(
        renderer.boundary_geometry_cache[&id].consecutive_cache_hits,
        PROMOTION_THRESHOLD - 1
    );

    // A frame with two slices of the capture. The hit under the narrow clip
    // reaches the threshold and queues the capture job. The slice under the
    // wide clip finds the entry does not cover it: the entry is dropped and
    // the boundary populated again.
    let both_frame = [narrow, wide.clone()];
    let rgba = render_drift_frame(
        &fixture,
        &mut renderer,
        &both_frame,
        &[slice_at(0), slice_at(1)],
    );
    assert_eq!(body_spots(&rgba), (Paint::Red, Paint::Blue));
    assert_eq!(
        renderer.boundary_populations, 2,
        "populated again under the wide clip"
    );
    let entry = &renderer.boundary_geometry_cache[&id];
    assert_eq!(entry.consecutive_cache_hits, 0, "populated this frame");
    assert!(
        !entry.raster_promoted && !renderer.boundary_raster_cache.contains(id),
        "no snapshot was made from the segments of the entry before this one"
    );

    // The wide body is replayed, promoted by hits of its own, and
    // composited from a snapshot of its own.
    let wide_frame = [wide];
    for frame in 0..=u64::from(PROMOTION_THRESHOLD) {
        let rgba = render_drift_frame(&fixture, &mut renderer, &wide_frame, &[slice_at(0)]);
        assert_eq!(
            body_spots(&rgba),
            (Paint::Red, Paint::Blue),
            "frame {frame} under the wide clip"
        );
    }
    assert!(
        renderer.boundary_raster_cache.contains(id),
        "promoted: the last frame was composited"
    );
    assert_eq!(renderer.boundary_populations, 2);
    assert_eq!(errors.get(), 0);
}

// ---------- PF-25: exhausting the boundary buffers drops the raster snapshots too ----------

/// PF-25: when a population finds the boundary buffers exhausted, every
/// retained entry is dropped to reclaim their slots. The raster snapshots
/// made from those entries must go too. An entry dropped at the end of a
/// frame takes its snapshot with it; these have no entry left to do that,
/// so the snapshot of a boundary that does not come back kept its texture
/// until the snapshot budget evicted it.
#[test]
fn exhausting_the_boundary_buffers_drops_the_raster_snapshots_too() {
    use crate::render::BoundaryCaptureId;
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);

    // A boundary promoted to a raster snapshot.
    let promoted = crate::interaction::ElementId::next_unique();
    let red = one_rect_body(0.0, Color::RED);
    let slice = hit_of_capture(promoted, BoundaryCaptureId::next(), 1);
    for _ in 0..=u64::from(PROMOTION_THRESHOLD) {
        render_drift_frame(&fixture, &mut renderer, &red, &[slice]);
    }
    assert!(
        renderer.boundary_raster_cache.contains(promoted),
        "the boundary was promoted: without a snapshot the test is vacuous"
    );

    // The buffers are full and cannot grow. The promoted boundary has left
    // the frame, and another boundary's first hit tries to populate.
    renderer.boundary_buffers.fill_for_test();
    let other = crate::interaction::ElementId::next_unique();
    let blue = one_rect_body(100.0, Color::BLUE);
    let slice = hit_of_capture(other, BoundaryCaptureId::next(), 1);
    let rgba = render_drift_frame(&fixture, &mut renderer, &blue, &[slice]);
    assert_eq!(
        body_spots(&rgba),
        (Paint::Neither, Paint::Blue),
        "the slice whose population was exhausted is drawn all the same"
    );
    assert!(
        renderer.boundary_geometry_cache.is_empty(),
        "exhaustion dropped every retained entry"
    );
    assert_eq!(
        renderer.boundary_raster_cache.len(),
        0,
        "and the snapshots made from them"
    );
    assert_eq!(errors.get(), 0);
}

// ---------- A raster snapshot is composited only over the body it was made from ----------

/// A clip that leaves the blue square of [`RedAndBlueSquares`] in view and
/// its red square out. The body it leaves is as large as the one
/// [`CLIP_OVER_RED`] leaves, a 40x40 square, and stands somewhere else.
const CLIP_OVER_BLUE: crate::layout::Rect = crate::layout::Rect::from_xywh(100.0, 0.0, 40.0, 40.0);

impl SquaresScene {
    /// Capture the boundary with no clip, populate it on the first hit (so
    /// that the entry holds both squares and covers every clip), and hold
    /// `clip` over it until it is composited from a raster snapshot of the
    /// body the clip leaves, which shows `shows`. Returns the capture's
    /// slice.
    fn promoted_under(
        &mut self,
        fixture: &test_gpu_fixture::TestGpuFixture,
        clip: crate::layout::Rect,
        shows: (Paint, Paint),
    ) -> crate::render::BoundarySlice {
        let captured = self.frame_under(fixture, None);
        assert!(!captured.slice.cache_hit);
        let populated = self.frame_under(fixture, None);
        assert!(populated.slice.cache_hit);
        assert_eq!(populated.populations, 1, "the first hit populates");
        self.hold_until_composited(fixture, clip, shows);
        captured.slice
    }

    /// Hold `clip` over the populated boundary until it is composited from
    /// a raster snapshot. The first hit under a clip that leaves another
    /// body starts the count of hits over, the hit that brings it to the
    /// threshold makes the snapshot, and the hit after that one is
    /// composited from it. Every frame shows `shows`, and what the same
    /// squares show with no boundary around them.
    fn hold_until_composited(
        &mut self,
        fixture: &test_gpu_fixture::TestGpuFixture,
        clip: crate::layout::Rect,
        shows: (Paint, Paint),
    ) {
        use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;

        let mut id = None;
        for hit in 0..=u64::from(PROMOTION_THRESHOLD) + 1 {
            let frame = self.frame_under(fixture, Some(clip));
            assert!(frame.slice.cache_hit, "{clip:?}, hit {hit}");
            assert_eq!(frame.spots, shows, "{clip:?}, hit {hit}");
            assert_eq!(frame.difference, None, "{clip:?}, hit {hit}");
            assert_eq!(
                frame.populations, 1,
                "{clip:?}, hit {hit}: a replay of the one population"
            );
            id = Some(frame.slice.boundary_id);
        }
        let id = id.expect("the loop ran");
        assert!(
            self.renderer.boundary_raster_cache.contains(id)
                && self.renderer.boundary_geometry_cache[&id].raster_promoted,
            "{clip:?}: the boundary is composited from a snapshot; without \
             one the test is vacuous"
        );
    }
}

/// A raster snapshot holds the body of the hit that made it: the capture
/// pass draws the entry's retained geometry into a texture as large as that
/// body's paint bounds, from where they are. A slice recorded under a clip
/// holds the primitives that reach into the clip and no others, so a clip
/// that moves changes the body, and the paint bounds with it, under one
/// capture id and over an entry that still covers the clip (it was
/// populated with no clip).
///
/// A body with other paint bounds of the same size was taken for the same
/// body moved by a translation: the snapshot was kept and composited at the
/// new bounds. Here that showed the red square where the blue one stands,
/// for as long as the clip stayed. Only a `replay_delta` moves a body, and
/// a slice under a clip carries none.
#[test]
fn a_snapshot_is_not_composited_over_another_body_of_the_same_size() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let mut scene = SquaresScene::new(&fixture);
    let captured = scene.promoted_under(&fixture, CLIP_OVER_RED, (Paint::Red, Paint::Neither));
    let id = captured.boundary_id;

    // The clip jumps from the red square to the blue one.
    let jumped = scene.frame_under(&fixture, Some(CLIP_OVER_BLUE));
    assert!(jumped.slice.cache_hit);
    assert_eq!(jumped.slice.capture_id, captured.capture_id);
    assert_eq!(
        jumped.spots,
        (Paint::Neither, Paint::Blue),
        "the blue square is under the clip"
    );
    assert_eq!(jumped.difference, None, "the clip over the blue square");
    assert_eq!(
        jumped.populations, 1,
        "the entry holds both squares: replayed, not populated again"
    );
    let entry = &scene.renderer.boundary_geometry_cache[&id];
    assert!(
        !scene.renderer.boundary_raster_cache.contains(id) && !entry.raster_promoted,
        "the snapshot of the red square went with the body it was made from"
    );
    assert_eq!(
        entry.consecutive_cache_hits, 0,
        "and the new body earns a snapshot of its own"
    );

    // Which it does; and then the clip jumps back.
    scene.hold_until_composited(&fixture, CLIP_OVER_BLUE, (Paint::Neither, Paint::Blue));
    let back = scene.frame_under(&fixture, Some(CLIP_OVER_RED));
    assert_eq!(back.spots, (Paint::Red, Paint::Neither));
    assert_eq!(back.difference, None, "the clip over the red square again");
    assert_eq!(back.populations, 1);
    assert!(!scene.renderer.boundary_raster_cache.contains(id));
    scene.assert_no_gpu_errors("a clip that jumps between bodies of one size");
}

/// The other side of the test above: a clip that moves and leaves the same
/// body does not cost the snapshot. The clips here all reach the red square
/// and not the blue one, so the body is the red square under each of them;
/// the one snapshot is composited under whichever clip the frame has.
#[test]
fn a_clip_change_that_leaves_the_body_as_it_was_keeps_the_snapshot() {
    use crate::layout::Rect;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let mut scene = SquaresScene::new(&fixture);
    let captured = scene.promoted_under(&fixture, CLIP_OVER_RED, (Paint::Red, Paint::Neither));
    let id = captured.boundary_id;
    let made_in_frame = scene
        .renderer
        .boundary_raster_cache
        .get(id)
        .expect("promoted")
        .captured_frame;

    for clip in [
        Rect::from_xywh(0.0, 0.0, 30.0, 40.0),
        Rect::from_xywh(10.0, 0.0, 50.0, 40.0),
        CLIP_OVER_RED,
    ] {
        let frame = scene.frame_under(&fixture, Some(clip));
        assert!(frame.slice.cache_hit, "{clip:?}");
        assert_eq!(frame.spots, (Paint::Red, Paint::Neither), "{clip:?}");
        assert_eq!(frame.difference, None, "{clip:?}");
        assert_eq!(frame.populations, 1, "{clip:?}");
        assert!(
            scene.renderer.boundary_geometry_cache[&id].raster_promoted,
            "{clip:?}: still promoted"
        );
        assert_eq!(
            scene
                .renderer
                .boundary_raster_cache
                .get(id)
                .map(|snapshot| snapshot.captured_frame),
            Some(made_in_frame),
            "{clip:?}: composited from the snapshot it had"
        );
    }
    scene.assert_no_gpu_errors("a clip that moves over one body");
}

// ---------- A clip that ends above the surface is a clip ----------

/// The squares of [`RedAndBlueSquares`] raised so that they stand 30 px
/// above the surface's top edge and reach 10 px into it.
const RAISED: crate::layout::Transform2D = crate::layout::Transform2D::translate(0.0, -30.0);
/// A clip over the upper part of the raised red square: it ends 10 px above
/// the surface's top edge, so nothing under it is in view.
const CLIP_ABOVE_THE_SURFACE: crate::layout::Rect =
    crate::layout::Rect::from_xywh(0.0, -50.0, 80.0, 40.0);
/// A clip over both raised squares that reaches into the surface.
const CLIP_INTO_THE_SURFACE: crate::layout::Rect =
    crate::layout::Rect::from_xywh(0.0, -50.0, 160.0, 100.0);

/// What a frame shows in the part of each raised square that is in view.
fn raised_spots(frame: &SquaresFrame) -> (Paint, Paint) {
    let width = DRIFT_VIEWPORT.0;
    (
        paint_at(&frame.rgba, width, 20, 5),
        paint_at(&frame.rgba, width, 120, 5),
    )
}

/// The tessellators spell "no clip" as a clip rect whose bottom is negative
/// (`UnifiedVertex::NO_CLIP`), and a clip that ends above the surface's top
/// edge has a negative bottom too. Scaled to physical pixels as it was
/// recorded, such a clip read as no clip at all, and what it should have
/// hidden was drawn in full wherever it reached into the surface.
///
/// Three places turn a recorded clip into a physical one, and each draws
/// one of the frames below: the replay or population of a cache-hit slice,
/// the uncached draw of a slice that is not a hit (the capture's frame),
/// and the clip scope of content with no boundary around it, which is what
/// every frame here is compared with.
#[test]
fn a_clip_that_ends_above_the_surface_hides_what_it_clips() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };

    // Captured in view with no clip, then hit under the clip.
    let mut scene = SquaresScene::new(&fixture);
    let captured = scene.frame(&fixture, None, RAISED);
    assert!(!captured.slice.cache_hit);
    assert_eq!(raised_spots(&captured), (Paint::Red, Paint::Blue));
    for hit in 0..2 {
        let hidden = scene.frame(&fixture, Some(CLIP_ABOVE_THE_SURFACE), RAISED);
        assert!(hidden.slice.cache_hit, "hit {hit}");
        assert_eq!(
            raised_spots(&hidden),
            (Paint::Neither, Paint::Neither),
            "hit {hit}: the clip ends above the surface, and so does all it shows"
        );
        assert_eq!(hidden.difference, None, "hit {hit}");
    }
    scene.assert_no_gpu_errors("a hit under a clip above the surface");

    // Captured under the clip: that frame's slice is not a hit.
    let mut scene = SquaresScene::new(&fixture);
    let captured = scene.frame(&fixture, Some(CLIP_ABOVE_THE_SURFACE), RAISED);
    assert!(!captured.slice.cache_hit);
    assert_eq!(
        raised_spots(&captured),
        (Paint::Neither, Paint::Neither),
        "captured under a clip that ends above the surface"
    );
    assert_eq!(captured.difference, None, "the capture's frame");
    scene.assert_no_gpu_errors("a capture under a clip above the surface");
}

/// PF-17 through the same hole. An entry populated under a clip that ends
/// above the surface recorded that clip, negative bottom and all, as the
/// clip of its population, and so passed for an entry populated with no
/// clip, which holds its whole capture and covers every clip. It holds what
/// reached into the clip above the surface: here the red square, not the
/// blue one. When the clip came into view the entry was replayed, and the
/// blue square stayed missing.
#[test]
fn a_boundary_hit_under_a_clip_above_the_surface_is_whole_once_the_clip_reaches_into_view() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let mut scene = SquaresScene::new(&fixture);
    let captured = scene.frame(&fixture, None, RAISED);
    assert!(!captured.slice.cache_hit);
    let hidden = scene.frame(&fixture, Some(CLIP_ABOVE_THE_SURFACE), RAISED);
    assert!(hidden.slice.cache_hit);
    assert_eq!(hidden.slice.capture_id, captured.slice.capture_id);

    // The population, the hits up to the promotion threshold, and two
    // frames composited from the snapshot.
    for frame in 0..6 {
        let shown = scene.frame(&fixture, Some(CLIP_INTO_THE_SURFACE), RAISED);
        assert!(shown.slice.cache_hit, "frame {frame}");
        assert_eq!(shown.slice.capture_id, captured.slice.capture_id);
        assert_eq!(
            raised_spots(&shown),
            (Paint::Red, Paint::Blue),
            "frame {frame}: both squares reach into view under the clip"
        );
        assert_eq!(shown.difference, None, "frame {frame}");
        assert_eq!(
            shown.populations, 1,
            "frame {frame}: populated from the whole body once the clip \
             showed any of it, and replayed since"
        );
    }
    scene.assert_no_gpu_errors("a clip that comes into view from above");
}

/// What the tests above come down to: a recorded clip that ends above the
/// surface becomes a physical clip that is empty on the surface, and not
/// the "no clip" its negative bottom spelled.
#[test]
fn a_clip_above_the_surface_is_not_mistaken_for_no_clip() {
    use boundary_slice::clip_covers;
    use support::physical_clip;

    use crate::layout::Rect;

    let viewport = Size::new(200.0, 100.0);
    // A clip is scaled edge by edge. Its left and top may lie off the
    // surface, and stay where they are.
    assert_eq!(
        physical_clip(Rect::from_xywh(10.0, 20.0, 100.0, 40.0), 2.0),
        [20.0, 40.0, 220.0, 120.0]
    );
    assert_eq!(
        physical_clip(Rect::from_xywh(-50.0, -40.0, 130.0, 80.0), 1.0),
        [-50.0, -40.0, 80.0, 40.0]
    );
    // A clip that ends at the surface's top edge already was a clip.
    let at_the_edge = physical_clip(Rect::from_xywh(0.0, -40.0, 80.0, 40.0), 1.0);
    assert_eq!(at_the_edge, [0.0, -40.0, 80.0, 0.0]);
    assert_eq!(
        ScissorRect::from_clip(at_the_edge, viewport),
        ClipScissor::Culled
    );

    // One that ends above it: the bottom is raised to the edge.
    let above = physical_clip(CLIP_ABOVE_THE_SURFACE, 2.0);
    assert_eq!(above, [0.0, -100.0, 160.0, 0.0]);
    assert_eq!(
        ScissorRect::from_clip(above, viewport),
        ClipScissor::Culled,
        "nothing under it is drawn"
    );
    let into_view = physical_clip(CLIP_INTO_THE_SURFACE, 2.0);
    assert!(
        !clip_covers(above, into_view),
        "a population under it does not cover a clip that reaches into view"
    );
    assert!(!clip_covers(above, UnifiedVertex::NO_CLIP));
    assert!(clip_covers(UnifiedVertex::NO_CLIP, above));
    assert!(
        clip_covers(into_view, above),
        "it lies inside the wider clip"
    );
}

/// An effect-flavour shader that composites its scratch texture unchanged,
/// so a shader-effect group shows what a compositing group shows.
const PASSTHROUGH_EFFECT: &str = "\
@fragment
fn fs_effect(in: VertexOutput) -> @location(0) vec4<f32> {
    return textureSample(src_texture, src_sampler, in.uv);
}
";

/// A clip that ends above the surface hides an effect group under it too,
/// on each scratch path: a compositing group, a blur group and a
/// shader-effect group. The group's children are drawn into a scratch
/// texture with no clip, and its composite is drawn in the main pass under
/// the clip the group inherits, which `physical_clip` made from the
/// recorded clip. Scaled as it was recorded, a clip above the surface has a
/// negative bottom, the tessellators' "no clip", and the composite would
/// show the whole group wherever it reaches into the surface.
#[test]
fn an_effect_group_under_a_clip_above_the_surface_draws_nothing() {
    use crate::layout::Rect;
    use crate::render::{ShaderRegistry, ShaderSchema, ShaderSource, ShaderUniforms};
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    // `renderer_with_error_counter`, with a passthrough effect registered:
    // an effect group whose shader is not registered draws nothing at all.
    let mut registry = ShaderRegistry::new();
    let passthrough = registry.register(
        "passthrough_effect",
        ShaderSource::Wgsl(PASSTHROUGH_EFFECT),
        ShaderSchema::effect(),
    );
    let layout = Arc::clone(&registry.lookup(passthrough).layout);
    let errors = crate::graphics::install_gpu_error_handlers(&fixture.device);
    let mut renderer = UnifiedRenderer::new(
        Arc::clone(&fixture.device),
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        Arc::new(Mutex::new(TextSystem::new())),
        &registry,
        errors.clone(),
    );
    // The squares of `RedAndBlueSquares` under `RAISED`: 30 px above the
    // surface's top edge, and 10 px into it.
    let squares = || {
        vec![
            Primitive::filled_rect(Rect::from_xywh(0.0, -30.0, 40.0, 40.0), Color::RED),
            Primitive::filled_rect(Rect::from_xywh(100.0, -30.0, 40.0, 40.0), Color::BLUE),
        ]
    };
    // Wraps the squares in one kind of effect group.
    type Effect = Box<dyn Fn(Vec<Primitive>) -> Primitive>;
    let groups: [(&str, Effect); 3] = [
        (
            "a compositing group",
            Box::new(Primitive::compositing_group),
        ),
        (
            "a blur group",
            Box::new(|children: Vec<Primitive>| Primitive::blur_group(children, 2.0)),
        ),
        (
            "a shader-effect group",
            Box::new(move |children: Vec<Primitive>| {
                Primitive::shader_effect_group(
                    children,
                    passthrough,
                    ShaderUniforms::new(Arc::clone(&layout)),
                )
            }),
        ),
    ];
    // Every group and clip is drawn before the assertion, so a failure
    // names each path that drew under the clip, not only the first.
    let mut failures = Vec::new();
    for (group, effect) in groups {
        for (clip, want) in [
            (CLIP_ABOVE_THE_SURFACE, (Paint::Neither, Paint::Neither)),
            (CLIP_INTO_THE_SURFACE, (Paint::Red, Paint::Blue)),
        ] {
            let frame = vec![Primitive::clipped_group(vec![effect(squares())], clip)];
            let rgba = render_drift_frame(&fixture, &mut renderer, &frame, &[]);
            let width = DRIFT_VIEWPORT.0;
            let got = (
                paint_at(&rgba, width, 20, 5),
                paint_at(&rgba, width, 120, 5),
            );
            if got != want {
                failures.push(format!("{group} under {clip:?}: {got:?}, want {want:?}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{failures:#?} (GPU errors: {})",
        errors.get()
    );
    assert_eq!(errors.get(), 0);
}

// ---------- A slice clipped off the surface keeps the entry it would replay ----------

/// A cache-hit slice whose clip leaves none of it on the surface draws
/// nothing, and returned before anything noted that its entry was in use:
/// the end of the frame dropped the entry and the raster snapshot with it,
/// as it drops those of a boundary the frame does not list at all. The
/// frame that brought the clip back populated the boundary again, and three
/// hits later captured a new snapshot.
///
/// The slice is in the frame, of the capture the entry holds, and its
/// geometry is as good as it was: the entry stays, and the frame that shows
/// the boundary again is composited from the snapshot it had.
///
/// The squares stand so that the blue one straddles the surface's right
/// edge, and the clip lies past that edge and over the part of the blue
/// square that is out of view.
#[test]
fn a_boundary_whose_clip_leaves_the_surface_keeps_what_it_retained() {
    use crate::layout::{Rect, Transform2D};
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let width = DRIFT_VIEWPORT.0;
    // The red square at x 90..130, the blue one at 190..230: the surface
    // ends at 200.
    let placed = Transform2D::translate(90.0, 0.0);
    let off_the_surface = Rect::from_xywh(205.0, 0.0, 20.0, 40.0);
    let spots = |frame: &SquaresFrame| {
        (
            paint_at(&frame.rgba, width, 110, 20),
            paint_at(&frame.rgba, width, 195, 20),
        )
    };

    let mut scene = SquaresScene::new(&fixture);
    let captured = scene.frame(&fixture, None, placed);
    assert!(!captured.slice.cache_hit);
    let id = captured.slice.boundary_id;
    // The population, the hits up to the promotion threshold, and one
    // frame composited from the snapshot.
    for hit in 0..=u64::from(PROMOTION_THRESHOLD) + 1 {
        let frame = scene.frame(&fixture, None, placed);
        assert_eq!(spots(&frame), (Paint::Red, Paint::Blue), "hit {hit}");
        assert_eq!(frame.difference, None, "hit {hit}");
        assert_eq!(frame.populations, 1, "hit {hit}");
    }
    let made_in_frame = scene
        .renderer
        .boundary_raster_cache
        .get(id)
        .expect("the boundary was promoted")
        .captured_frame;

    for frame in 0..3 {
        let culled = scene.frame(&fixture, Some(off_the_surface), placed);
        assert!(culled.slice.cache_hit, "culled frame {frame}");
        assert_eq!(culled.slice.capture_id, captured.slice.capture_id);
        assert_eq!(
            spots(&culled),
            (Paint::Neither, Paint::Neither),
            "culled frame {frame}: the clip shows nothing of the surface"
        );
        assert_eq!(culled.difference, None, "culled frame {frame}");
        assert!(
            culled.retained,
            "culled frame {frame}: the entry outlives a frame that draws \
             nothing of it"
        );
    }

    for frame in 0..2 {
        let back = scene.frame(&fixture, None, placed);
        assert!(back.slice.cache_hit, "back, frame {frame}");
        assert_eq!(
            spots(&back),
            (Paint::Red, Paint::Blue),
            "back, frame {frame}"
        );
        assert_eq!(back.difference, None, "back, frame {frame}");
        assert_eq!(
            back.populations, 1,
            "back, frame {frame}: nothing was populated again"
        );
        assert_eq!(
            scene
                .renderer
                .boundary_raster_cache
                .get(id)
                .map(|snapshot| snapshot.captured_frame),
            Some(made_in_frame),
            "back, frame {frame}: composited from the snapshot it had"
        );
    }
    scene.assert_no_gpu_errors("a clip that leaves the surface and returns");
}

/// What a culled slice keeps is the entry it would replay. A culled hit of
/// another capture finds an entry that is not its own; that one is left
/// alone, and the end of the frame drops it and returns its slots, as for
/// any entry no slice of the frame used.
#[test]
fn a_culled_hit_of_another_capture_does_not_keep_the_entry() {
    use crate::layout::Rect;
    use crate::render::BoundaryCaptureId;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(std::time::Duration::MAX);
    let id = crate::interaction::ElementId::next_unique();
    // A rect that straddles the surface's right edge at x = 200, with no
    // clip, and the same rect under a clip that lies past that edge.
    let rect = Primitive::filled_rect(Rect::from_xywh(190.0, 0.0, 40.0, 40.0), Color::BLUE);
    let in_view = vec![rect.clone()];
    let culled = vec![Primitive::clipped_group(
        vec![rect],
        Rect::from_xywh(205.0, 0.0, 20.0, 40.0),
    )];
    let first = BoundaryCaptureId::next();

    render_drift_frame(
        &fixture,
        &mut renderer,
        &in_view,
        &[hit_of_capture(id, first, 1)],
    );
    assert!(renderer.boundary_geometry_cache.contains_key(&id));
    assert_ne!(allocated_boundary_bytes(&renderer), (0, 0), "populated");

    let rgba = render_drift_frame(
        &fixture,
        &mut renderer,
        &culled,
        &[hit_of_capture(id, first, 1)],
    );
    assert_eq!(paint_at(&rgba, DRIFT_VIEWPORT.0, 195, 20), Paint::Neither);
    assert!(
        renderer.boundary_geometry_cache.contains_key(&id),
        "a culled hit of the capture the entry holds keeps it"
    );

    render_drift_frame(
        &fixture,
        &mut renderer,
        &culled,
        &[hit_of_capture(id, BoundaryCaptureId::next(), 1)],
    );
    assert!(
        !renderer.boundary_geometry_cache.contains_key(&id),
        "a culled hit of another capture does not"
    );
    assert_eq!(
        allocated_boundary_bytes(&renderer),
        (0, 0),
        "and its slots went back"
    );
    assert_eq!(renderer.boundary_populations, 1);
    assert_eq!(errors.get(), 0);
}

// ---------- The text seam kui-test's oracle draws text through ----------

/// `placed_text_glyphs` puts each glyph bitmap where `tessellate_text` puts
/// that glyph's quad, so the oracle composites kui's glyphs where kui draws
/// them. Plain, moved by a fraction of a pixel, scaled and wrapped onto a
/// second line, at one and at two physical pixels to the logical one.
#[test]
fn placed_text_glyphs_match_the_tessellated_glyph_quads() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let text_of = |primitive: Primitive| match primitive {
        Primitive::Text(text) => text,
        _ => unreachable!("a text primitive"),
    };
    let style = crate::style::TextStyle::new()
        .font_size(17.0)
        .color(crate::style::Color::BLUE);
    let plain = Primitive::text("Fg R", crate::layout::Point::new(2.25, 3.5), style);
    let mut wrapped = text_of(plain.clone());
    wrapped.max_width = Some(24.0);
    let texts = [
        (text_of(plain.clone()), 1),
        (
            text_of(plain.transformed(&crate::layout::Transform2D::translate(10.5, 4.25))),
            1,
        ),
        (
            text_of(plain.transformed(&crate::layout::Transform2D::scale_uniform(1.5))),
            1,
        ),
        (wrapped, 2),
    ];
    let mut renderer = reference_renderer(&fixture);
    for (which, (text, lines)) in texts.iter().enumerate() {
        for scale in [1.0_f32, 2.0] {
            let mut vertices = Vec::new();
            let mut indices = Vec::new();
            renderer.tessellate_text(
                text,
                scale,
                UnifiedVertex::NO_CLIP,
                &mut vertices,
                &mut indices,
            );
            let quads: Vec<[f32; 4]> = vertices
                .chunks_exact(4)
                .map(|quad| {
                    [
                        quad[0].position[0],
                        quad[0].position[1],
                        quad[3].position[0],
                        quad[3].position[1],
                    ]
                })
                .collect();
            let (color, glyphs) = super::placed_text_glyphs(&renderer.text_system, text, scale);
            let placed: Vec<[f32; 4]> = glyphs
                .iter()
                .map(|glyph| {
                    [
                        glyph.left as f32,
                        glyph.top as f32,
                        (glyph.left + glyph.raster.width as i32) as f32,
                        (glyph.top + glyph.raster.height as i32) as f32,
                    ]
                })
                .collect();
            assert!(!placed.is_empty(), "text {which} at {scale}x places glyphs");
            assert_eq!(placed, quads, "text {which} at {scale}x");
            let baselines: std::collections::BTreeSet<i32> = glyphs
                .iter()
                .map(|glyph| glyph.top + glyph.raster.bearing_y)
                .collect();
            assert_eq!(
                baselines.len(),
                *lines,
                "text {which} at {scale}x sets its glyphs on {lines} line(s)"
            );
            assert_eq!(color, crate::style::Color::BLUE);
        }
    }
}

// ---------- GPU-15: an offscreen composite is upright and unringed ----------

/// GPU-15: an offscreen group composites what its children draw, where
/// they draw it. Blue, green and red marks at three corners of a 48 px
/// square, drawn inline, inside a compositing group, a drawing group and a
/// mask group whose mask covers the frame, give one frame.
///
/// A composite that samples its scratch texture upside down swaps the
/// marks' rows within the group's dest, and one whose coverage ramp dims the
/// pixels along the dest's edges dims the marks, which lie on them. Either
/// shows as a difference from the inline frame.
#[test]
fn a_composited_group_shows_what_its_children_show_without_it() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let marks = || {
        vec![
            Primitive::filled_rect(
                Rect::from_xywh(10.0, 10.0, 8.0, 8.0),
                crate::style::Color::BLUE,
            ),
            Primitive::filled_rect(
                Rect::from_xywh(50.0, 10.0, 8.0, 8.0),
                crate::style::Color::GREEN,
            ),
            Primitive::filled_rect(
                Rect::from_xywh(50.0, 50.0, 8.0, 8.0),
                crate::style::Color::RED,
            ),
        ]
    };
    let inline = boundary_blocks::reference(&fixture, &marks());
    let (width, height) = DRIFT_VIEWPORT;
    let mask = vec![Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, width as f32, height as f32),
        crate::style::Color::WHITE,
    )];
    let groups = [
        ("a compositing group", Primitive::compositing_group(marks())),
        ("a drawing group", Primitive::drawing_group(marks(), 7)),
        ("a mask group", Primitive::mask_group(mask, marks())),
    ];
    let failures: Vec<String> = groups
        .into_iter()
        .filter_map(|(what, group)| {
            let grouped = boundary_blocks::reference(&fixture, &[group]);
            frame_difference(&grouped, &inline).map(|difference| format!("{what}: {difference}"))
        })
        .collect();
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A rounded backdrop blur covers each pixel by the box filter of its
/// rounded-rect SDF: `clamp(0.5 - dist / width, 0, 1)` at the pixel's
/// centre, where `width` is the L1 norm of the SDF's gradient there. That
/// norm is 1 along a straight edge and n.x + n.y across a corner's arc of
/// unit normal n, so the arc's pixels ramp over a wider band than the
/// edges' pixels do.
///
/// The backdrop is one translucent blue, so its blur is that blue again and
/// the premultiplied composite leaves a pixel's alpha at
/// `a + coverage * a * (1 - a)`, `a` the backdrop's alpha. Every pixel of
/// the dest, and of a margin around it the composite must leave alone, is
/// held to that within one stored byte. The width is measured from the SDF
/// by central differences, not taken from the shader's own case split.
#[test]
fn a_rounded_backdrop_blur_covers_each_pixel_by_the_box_filter_of_its_sdf() {
    use crate::layout::CornerRadii;
    use crate::render::primitives::BackdropBlurPrimitive;

    /// The dest: a 48 px square at (10, 10), its corners of radius 16.
    const ORIGIN: u32 = 10;
    const SIDE: u32 = 48;
    const RADIUS: f64 = 16.0;
    /// The pixels around the dest that the check covers too.
    const MARGIN: u32 = 2;

    /// The dest's signed distance at `p`, measured from its centre:
    /// negative inside, positive outside.
    fn dest_sdf(p: (f64, f64)) -> f64 {
        let half = f64::from(SIDE) / 2.0;
        let inset = (p.0.abs() - half + RADIUS, p.1.abs() - half + RADIUS);
        inset.0.max(inset.1).min(0.0) + inset.0.max(0.0).hypot(inset.1.max(0.0)) - RADIUS
    }

    /// The L1 norm of [`dest_sdf`]'s gradient at `p`, by central
    /// differences.
    fn dest_sdf_l1_gradient(p: (f64, f64)) -> f64 {
        const STEP: f64 = 1e-4;
        let along_x = (dest_sdf((p.0 + STEP, p.1)) - dest_sdf((p.0 - STEP, p.1))) / (2.0 * STEP);
        let along_y = (dest_sdf((p.0, p.1 + STEP)) - dest_sdf((p.0, p.1 - STEP))) / (2.0 * STEP);
        along_x.abs() + along_y.abs()
    }

    /// The box filter's coverage of the pixel centred at `p`.
    fn box_filter_coverage(p: (f64, f64)) -> f64 {
        (0.5 - dest_sdf(p) / dest_sdf_l1_gradient(p)).clamp(0.0, 1.0)
    }

    /// Tolerance of the check's own arithmetic, far below a stored byte.
    const NOISE: f64 = 1e-6;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (width, height) = DRIFT_VIEWPORT;
    let rgba = boundary_blocks::reference(
        &fixture,
        &[
            Primitive::filled_rect(
                Rect::from_xywh(0.0, 0.0, width as f32, height as f32),
                crate::style::Color::BLUE.with_alpha(128),
            ),
            Primitive::BackdropBlur(BackdropBlurPrimitive::new(
                Rect::from_xywh(ORIGIN as f32, ORIGIN as f32, SIDE as f32, SIDE as f32),
                CornerRadii::all(RADIUS as f32),
                1.0,
            )),
        ],
    );
    let alpha_at = |x: u32, y: u32| rgba[((y * width + x) * 4 + 3) as usize];

    // Far from the dest the frame holds the backdrop as drawn. An alpha of
    // about one half makes the composite's term `a * (1 - a)` a quarter,
    // so coverage 0 to 1 spans 64 stored levels.
    let backdrop_alpha = alpha_at(150, 50);
    assert!(
        (127..=128).contains(&backdrop_alpha),
        "the backdrop's alpha is about one half, got {backdrop_alpha}"
    );
    let backdrop = f64::from(backdrop_alpha) / 255.0;

    let centre = f64::from(ORIGIN) + f64::from(SIDE) / 2.0;
    let pixel = |x: u32, y: u32| (f64::from(x) + 0.5 - centre, f64::from(y) + 0.5 - centre);
    // The check's own anchors: the dest's corner pixel lies outside the
    // arc, and the pixel halfway down its left edge is fully inside.
    assert!(box_filter_coverage(pixel(ORIGIN, ORIGIN)) < NOISE);
    assert!(box_filter_coverage(pixel(ORIGIN, ORIGIN + SIDE / 2)) > 1.0 - NOISE);

    let span = ORIGIN - MARGIN..ORIGIN + SIDE + MARGIN;
    let mut ramped_on_an_arc = 0_u32;
    let mut failures = Vec::new();
    for y in span.clone() {
        for x in span.clone() {
            let coverage = box_filter_coverage(pixel(x, y));
            if coverage > NOISE
                && coverage < 1.0 - NOISE
                && dest_sdf_l1_gradient(pixel(x, y)) > 1.0 + NOISE
            {
                ramped_on_an_arc += 1;
            }
            let want = 255.0 * (backdrop + coverage * backdrop * (1.0 - backdrop));
            let got = alpha_at(x, y);
            if (f64::from(got) - want).abs() > 1.0 {
                failures.push(format!(
                    "({x}, {y}): alpha {got}, want {want:.2} at coverage {coverage:.3}"
                ));
            }
        }
    }
    assert!(
        ramped_on_an_arc > 0,
        "the check covers pixels the arcs cover in part"
    );
    assert!(
        failures.is_empty(),
        "{} pixels differ: {failures:#?}",
        failures.len()
    );
}

// ---------- PPD-4: scratch textures the device allows ----------

/// PPD-4: a blur group's scratch texture is no larger than the device
/// allows. The fixture's device allows 2,048 px a side. A blur group 2,100
/// px wide asks for a 2,104 px scratch (its content and the radius on each
/// side). A pool that clamps only to its own 4,096 px cap rounds that up to
/// 2,112, a texture the device rejects with a validation error, and with it
/// the frame's whole encoder.
#[test]
fn a_blur_group_wider_than_the_device_allows_renders_without_a_gpu_error() {
    use crate::layout::Rect;
    use crate::style::Color;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    assert!(
        fixture.device.limits().max_texture_dimension_2d < 2_104,
        "the device must allow less than the blur's scratch, or the test is vacuous"
    );
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let wide = vec![Primitive::blur_group(
        vec![Primitive::filled_rect(
            Rect::from_xywh(0.0, 20.0, 2_100.0, 60.0),
            Color::RED,
        )],
        2.0,
    )];

    let rgba = render_drift_frame(&fixture, &mut renderer, &wide, &[]);

    assert_eq!(errors.get(), 0, "the scratch texture fits the device");
    assert_eq!(
        paint_at(&rgba, DRIFT_VIEWPORT.0, 100, 30),
        Paint::Red,
        "the blurred rect is drawn"
    );
}

/// A blur group's offscreen inner pass draws through every geometry
/// pipeline: sharp rects, rounded rects, lines and paths. Each binds its
/// uniforms with the one dynamic offset its layout declares, so the frame
/// raises no GPU error and every child shows through the blur.
#[test]
fn a_blur_group_draws_every_geometry_pipeline_without_a_gpu_error() {
    use crate::layout::{CornerRadii, Point, Rect};
    use crate::render::primitives::{PathCommand, PathPrimitive, RectPrimitive};
    use crate::style::{Color, Stroke};

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    // Four red bands, each 60 px wide from x = 20, centred on these rows.
    let rows = [
        ("sharp rect", 12),
        ("rounded rect", 37),
        ("line", 62),
        ("path", 87),
    ];
    let children = vec![
        Primitive::filled_rect(Rect::from_xywh(20.0, 2.0, 60.0, 20.0), Color::RED),
        Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(20.0, 27.0, 60.0, 20.0))
                .fill(Color::RED)
                .corner_radii(CornerRadii::all(6.0)),
        ),
        Primitive::line(
            Point::new(20.0, 62.0),
            Point::new(80.0, 62.0),
            Stroke::new(Color::RED, 10.0),
        ),
        Primitive::Path(
            PathPrimitive::new(vec![
                PathCommand::MoveTo(Point::new(20.0, 87.0)),
                PathCommand::LineTo(Point::new(80.0, 87.0)),
            ])
            .stroke(Stroke::new(Color::RED, 10.0)),
        ),
    ];

    let rgba = render_drift_frame(
        &fixture,
        &mut renderer,
        &[Primitive::blur_group(children, 2.0)],
        &[],
    );

    assert_eq!(errors.get(), 0, "every inner-pass bind matches its layout");
    for (pipeline, y) in rows {
        assert_eq!(
            paint_at(&rgba, DRIFT_VIEWPORT.0, 50, y),
            Paint::Red,
            "{pipeline}"
        );
    }
}

// ---------- Compile counts (ADR-047 rule 5) ----------

/// A renderer with no user shader and no error handler installed on the
/// fixture's device, on a fresh set with no worker, so every compile of its
/// construction runs on the calling thread.
fn renderer_for_compile_count(fixture: &test_gpu_fixture::TestGpuFixture) -> UnifiedRenderer {
    UnifiedRenderer::with_pipelines(
        &set_without_worker(fixture, crate::render::ShaderRegistry::new()),
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        Arc::new(Mutex::new(TextSystem::new())),
        crate::graphics::GpuErrorCount::default(),
    )
}

/// A renderer's construction counts every compile on the calling thread:
/// 6 engine modules and 18 engine pipelines (computed from the builders),
/// with no user shader. A test thread carries no frame-path mark, so all 24
/// are worker compiles.
#[test]
fn a_renderer_counts_twenty_four_compiles_on_a_worker_thread() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let before = crate::metrics::counters::PipelineCompiles::this_thread();
    let renderer = renderer_for_compile_count(&fixture);
    let compiled = crate::metrics::counters::PipelineCompiles::this_thread().since(before);
    drop(renderer);
    assert_eq!(
        compiled,
        crate::metrics::counters::PipelineCompiles {
            frame_path: 0,
            worker: 24
        }
    );
}

/// A pipeline set with no worker: it builds a descriptor only when a
/// renderer waits for it, on the waiting thread.
fn set_without_worker(
    fixture: &test_gpu_fixture::TestGpuFixture,
    registry: crate::render::ShaderRegistry,
) -> Arc<crate::render::PipelineSet> {
    crate::render::PipelineSet::with_build_threads(
        Arc::clone(&fixture.device),
        Arc::new(registry),
        0,
    )
}

/// Renderers on one set share its pipelines; the second one compiles
/// nothing (24 = 6 modules and 18 pipelines, computed).
#[test]
fn a_second_renderer_on_the_same_set_compiles_nothing() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let set = set_without_worker(&fixture, crate::render::ShaderRegistry::new());
    let renderer = |set: &Arc<crate::render::PipelineSet>| {
        UnifiedRenderer::with_pipelines(
            set,
            Arc::clone(&fixture.queue),
            TextureFormat::Rgba8UnormSrgb,
            Arc::new(Mutex::new(TextSystem::new())),
            crate::graphics::GpuErrorCount::default(),
        )
    };
    let before = crate::metrics::counters::PipelineCompiles::this_thread();
    let first = renderer(&set);
    let after_first = crate::metrics::counters::PipelineCompiles::this_thread();
    let second = renderer(&set);
    let after_second = crate::metrics::counters::PipelineCompiles::this_thread();
    assert_eq!(after_first.since(before).worker, 24);
    assert_eq!(after_second.since(after_first).total(), 0);
    assert!(Arc::ptr_eq(first.pipelines(), second.pipelines()));
}

// ---------- The bound-pipeline tag and the skipped-primitive re-arm ----------

/// The bound-pipeline tag names the public kind and variant. Composite
/// quads name their real kind, so no composite tag equals a geometry tag.
#[test]
fn the_bound_pipeline_tag_names_kind_and_variant() {
    assert_eq!(
        BoundPipeline::geometry(
            super::support::GeometryPipeline::RoundedRect,
            PipelineVariant::Opaque
        ),
        BoundPipeline {
            kind: PipelineKind::RoundedRect,
            variant: PipelineVariant::Opaque,
        }
    );
    let composites = [
        BoundPipeline {
            kind: PipelineKind::BlurComposite,
            variant: PipelineVariant::DepthNoop,
        },
        BoundPipeline {
            kind: PipelineKind::StaticGraphic,
            variant: PipelineVariant::DepthNoop,
        },
    ];
    for pipeline in [
        super::support::GeometryPipeline::Unified,
        super::support::GeometryPipeline::RoundedRect,
        super::support::GeometryPipeline::LineAA,
        super::support::GeometryPipeline::PathAA,
    ] {
        for variant in [
            PipelineVariant::Translucent,
            PipelineVariant::Opaque,
            PipelineVariant::DepthNoop,
        ] {
            assert!(!composites.contains(&BoundPipeline::geometry(pipeline, variant)));
        }
    }
}

const PAINT_SHADER_READING_A_COLOR: &str = "\
@group(1) @binding(0) var<uniform> user: UserUniforms;

@fragment
fn fs_paint(in: VertexOutput) -> @location(0) vec4<f32> {
    return user.color;
}
";

/// A registry with one paint shader that reads a `color` uniform.
fn registry_with_a_paint_shader() -> (crate::render::ShaderRegistry, ShaderId) {
    let mut registry = crate::render::ShaderRegistry::new();
    let id = registry.register(
        "solid_color",
        crate::render::ShaderSource::Wgsl(PAINT_SHADER_READING_A_COLOR),
        crate::render::ShaderSchema::paint().with(crate::render::UniformField::new(
            "color",
            crate::render::UniformKind::Vec4,
        )),
    );
    (registry, id)
}

/// A user-shader primitive whose pipeline is still building is skipped and
/// flagged; the window's repaint is called when the pipeline lands, and the
/// next frame's poll installs it.
#[test]
fn a_pending_user_pipeline_skips_its_primitive_and_repaints_when_ready() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (registry, shader) = registry_with_a_paint_shader();
    let layout = Arc::clone(&registry.lookup(shader).layout);
    let set = crate::render::PipelineSet::with_build_threads(
        Arc::clone(&fixture.device),
        Arc::new(registry),
        1,
    );
    let mut renderer = UnifiedRenderer::with_pipelines(
        &set,
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        Arc::new(Mutex::new(TextSystem::new())),
        crate::graphics::GpuErrorCount::default(),
    );
    // Construction waits for every registered shader, so a pending
    // pipeline is staged: the same shader at a format nothing has built
    // stands in for a descriptor asked for after construction. Nothing is
    // drawn with it.
    let late = crate::render::PipelineDesc::user(
        shader,
        crate::render::ShaderFlavor::Paint,
        TextureFormat::Rgba8Unorm,
    );
    renderer.shader_pipelines[0] = None;
    renderer.pending_user_pipelines.push((0, late));
    let (tx, rx) = std::sync::mpsc::channel();
    renderer.set_repaint(crate::render::Repaint::new(move || {
        let _ = tx.send(());
    }));

    let hold = set.hold_worker();
    renderer.poll_pending_user_pipelines();
    assert_eq!(renderer.pending_user_pipelines.len(), 1, "still building");
    let primitive = crate::render::ShaderPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 32.0, 32.0),
        shader,
        crate::render::ShaderUniforms::new(layout),
    );
    let mut batches = Vec::new();
    renderer.tessellate_shader_paint(
        &primitive,
        1.0,
        [0.0, 0.0, 64.0, 64.0],
        Size::new(64.0, 64.0),
        &mut batches,
    );
    assert!(
        batches.is_empty(),
        "nothing is drawn while the pipeline builds"
    );
    assert!(renderer.take_skipped_primitive());
    assert!(
        !renderer.take_skipped_primitive(),
        "taking the flag clears it"
    );

    drop(hold);
    rx.recv_timeout(std::time::Duration::from_mins(2))
        .expect("the window is asked to repaint when the pipeline lands");
    renderer.poll_pending_user_pipelines();
    assert!(renderer.pending_user_pipelines.is_empty());
    assert!(renderer.shader_pipelines[0].is_some());
}

/// A frame polls the pending user pipelines before it tessellates, so a
/// pipeline that landed since the last frame draws its primitive in the
/// frame that installs it.
#[test]
fn a_frame_installs_a_landed_user_pipeline_before_it_tessellates() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (registry, shader) = registry_with_a_paint_shader();
    let layout = Arc::clone(&registry.lookup(shader).layout);
    let set = set_without_worker(&fixture, registry);
    let mut renderer = UnifiedRenderer::with_pipelines(
        &set,
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        Arc::new(Mutex::new(TextSystem::new())),
        crate::graphics::GpuErrorCount::default(),
    );
    // Staged as pending, at the format construction built, so the set
    // holds it already: the frame's poll is what installs it.
    let landed = crate::render::PipelineDesc::user(
        shader,
        crate::render::ShaderFlavor::Paint,
        TextureFormat::Rgba8UnormSrgb,
    );
    renderer.shader_pipelines[0] = None;
    renderer.pending_user_pipelines.push((0, landed));
    let primitive = Primitive::Shader(crate::render::ShaderPrimitive::new(
        Rect::from_xywh(0.0, 0.0, 32.0, 32.0),
        shader,
        crate::render::ShaderUniforms::new(layout),
    ));

    render_drift_frame(&fixture, &mut renderer, &[primitive], &[]);

    assert!(renderer.pending_user_pipelines.is_empty());
    assert!(renderer.shader_pipelines[0].is_some());
    assert!(
        !renderer.take_skipped_primitive(),
        "the primitive is drawn in the frame that installs its pipeline"
    );
}

/// A shader-effect group whose pipeline is still building is skipped and
/// flagged, as a paint primitive is.
#[test]
fn a_shader_effect_group_whose_pipeline_builds_is_skipped_and_flagged() {
    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let mut registry = crate::render::ShaderRegistry::new();
    let passthrough = registry.register(
        "passthrough_effect",
        crate::render::ShaderSource::Wgsl(PASSTHROUGH_EFFECT),
        crate::render::ShaderSchema::effect(),
    );
    let layout = Arc::clone(&registry.lookup(passthrough).layout);
    let set = set_without_worker(&fixture, registry);
    let mut renderer = UnifiedRenderer::with_pipelines(
        &set,
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        Arc::new(Mutex::new(TextSystem::new())),
        crate::graphics::GpuErrorCount::default(),
    );
    renderer.shader_pipelines[0] = None;
    let group = Primitive::shader_effect_group(
        vec![Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 40.0, 40.0),
            crate::style::Color::RED,
        )],
        passthrough,
        crate::render::ShaderUniforms::new(layout),
    );

    render_drift_frame(&fixture, &mut renderer, &[group], &[]);

    assert!(renderer.take_skipped_primitive());
}

/// `render_stage_remaining` is r(T) less the time since the stage began,
/// with one clock read, and r(T) outside a frame, with no clock read.
/// Before any stage was begun it is the gate's default budget. The r(T)
/// handed over differs from that default, so a read that used the default
/// would fail.
#[test]
fn render_stage_remaining_counts_from_the_stage_start() {
    use std::time::{Duration, Instant};

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, _errors) = renderer_with_error_counter(&fixture);
    let taken = Instant::now();
    renderer
        .population_gate
        .stop_clock(taken + Duration::from_micros(500), &[]);
    assert_eq!(
        renderer.render_stage_remaining(),
        population_gate::PopulationGate::DEFAULT_BUDGET,
        "no stage yet: the default r(T)"
    );
    let budget = Duration::from_millis(3);
    assert_ne!(budget, population_gate::PopulationGate::DEFAULT_BUDGET);
    renderer.begin_render_stage(budget, Some(taken));
    renderer
        .population_gate
        .begin_frame(|| unreachable!("the stage start is the frame's clock"));
    let reads = renderer.population_gate.clock_reads();
    assert_eq!(
        renderer.render_stage_remaining(),
        Duration::from_micros(2_500)
    );
    assert_eq!(
        renderer.population_gate.clock_reads(),
        reads + 1,
        "one clock read"
    );
    renderer.population_gate.end_frame();
    let reads = renderer.population_gate.clock_reads();
    assert_eq!(
        renderer.render_stage_remaining(),
        budget,
        "outside a frame: r(T)"
    );
    assert_eq!(
        renderer.population_gate.clock_reads(),
        reads,
        "outside a frame nothing is spent, so the clock is not read"
    );
}

/// `defer_render_work` sorts deferred work by this frame's r(T): work whose
/// estimate fits re-arms its region, work whose estimate alone exceeds r(T)
/// is counted, and the render thread takes the frame's deferrals once.
/// Mid-frame, with less than r(T) left and an r(T) that is not the gate's
/// default, so a sort by what is left or by the default would fail.
#[test]
fn defer_render_work_rearms_what_fits_and_counts_what_never_fits() {
    use std::time::{Duration, Instant};

    use crate::layout::Rect;

    let Some(fixture) = test_gpu_fixture::TestGpuFixture::try_new() else {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
        return;
    };
    let (mut renderer, _errors) = renderer_with_error_counter(&fixture);
    let taken = Instant::now();
    let budget = Duration::from_millis(3);
    assert!(budget > population_gate::PopulationGate::DEFAULT_BUDGET);
    renderer.begin_render_stage(budget, Some(taken));
    renderer
        .population_gate
        .stop_clock(taken + Duration::from_micros(1_500), &[]);
    renderer
        .population_gate
        .begin_frame(|| unreachable!("the stage start is the frame's clock"));
    assert_eq!(
        renderer.render_stage_remaining(),
        Duration::from_micros(1_500)
    );
    renderer.defer_render_work(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        Duration::from_millis(1),
    );
    // More than is left of this frame and more than the default r(T), but
    // within this frame's r(T): it fits a later frame.
    renderer.defer_render_work(
        Rect::from_xywh(20.0, 0.0, 10.0, 10.0),
        Duration::from_micros(2_500),
    );
    renderer.defer_render_work(
        Rect::from_xywh(0.0, 50.0, 10.0, 10.0),
        budget + Duration::from_nanos(1),
    );
    let deferrals = renderer.take_render_deferrals();
    assert_eq!((deferrals.fitting(), deferrals.never_fits()), (2, 1));
    assert_eq!(
        deferrals.rearm_region(),
        Some(Rect::from_xywh(0.0, 0.0, 30.0, 10.0))
    );
    assert!(renderer.take_render_deferrals().is_empty(), "taken once");
}

mod block_copies;
mod boundary_blocks;
mod effect_work;
mod population_measure;
mod snapshot_pixels;
mod steady_bindings;
