//! GPU data types for rendering.

/// Uniform data for the shader.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Uniforms {
    /// Viewport size for coordinate conversion.
    pub viewport_size: [f32; 2],
    /// World-space pixel offset added to each vertex `position` before the
    /// NDC transform. The main pass passes `[0.0, 0.0]` (no offset). The
    /// raster-cache snapshot pass passes `-paint_bounds.origin` so retained
    /// boundary geometry — whose vertices carry world-space pixel coords —
    /// lands at `(0, 0)` in the scratch texture. See ADR-002.
    pub origin_offset: [f32; 2],
}

/// Uniform data for the separable Gaussian blur and composite shaders.
///
/// Both shaders share this layout so the same uniform buffer + bind
/// group layout can drive blur passes and the final composite.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct BlurUniforms {
    /// Inverse of source-texture dimensions (1.0 / dim) per axis.
    pub texel_size: [f32; 2],
    /// Effective blur radius in source pixels.
    pub radius: f32,
    /// 0.0 = horizontal pass, 1.0 = vertical pass.
    pub direction: f32,
    /// NDC-space top-left of the composite quad (composite pipeline only;
    /// ignored by blur passes).
    pub dest_min_ndc: [f32; 2],
    /// NDC-space bottom-right of the composite quad.
    pub dest_max_ndc: [f32; 2],
    /// UV-space top-left into the source texture. For full-texture
    /// passes (blur H/V), this is `(0, 0)` and `uv_max` is `(1, 1)`.
    /// For composite passes that sample the in-use sub-region of an
    /// over-quantised scratch texture, this clamps the sampled area.
    pub uv_min: [f32; 2],
    /// UV-space bottom-right into the source texture.
    pub uv_max: [f32; 2],
    /// Corner radii in physical pixels, in CSS order: top-left, top-right,
    /// bottom-right, bottom-left. The composite shader evaluates a
    /// rounded-rect SDF against `dest_size_px` and multiplies the sampled
    /// alpha by the resulting coverage so the blurred backdrop is masked
    /// to the primitive's rounded shape. Pass `[0, 0, 0, 0]` for sharp
    /// rectangles (group blur composite); blur H/V passes ignore this.
    pub corner_radii_px: [f32; 4],
    /// Destination quad size in physical pixels. Required by the SDF mask
    /// to translate the per-fragment dest UV into a pixel-space position.
    /// Pass `[0, 0]` for the blur H/V passes — they ignore it.
    pub dest_size_px: [f32; 2],
    /// Padding to keep the block at a 16-byte multiple per UBO alignment.
    pub _pad: [f32; 2],
}

/// Engine uniforms bound at `@group(0) @binding(0)` for user shaders.
///
/// The vertex shader skeleton emitted by
/// [`engine_preamble_wgsl`](crate::render::engine_preamble_wgsl) reads
/// `dest_rect_ndc` (where to place the quad in NDC space), `uv_rect`
/// (the UV range the fragment shader will see), and `depth` (Phase
/// C.2.2 — the per-primitive z slot the v2 dispatch path resolves from
/// `batch_sort`, written into `position.z` so the depth-buffer's
/// `GreaterEqual` test works correctly relative to surrounding v2
/// primitives). Padding keeps the block at a 16-byte multiple per UBO
/// alignment rules.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct ShaderEngineUniforms {
    /// NDC-space top-left (xy) and bottom-right (zw) of the quad.
    pub dest_rect_ndc: [f32; 4],
    /// UV-space top-left (xy) and bottom-right (zw) — typically `(0, 0, 1, 1)`.
    pub uv_rect: [f32; 4],
    /// Per-primitive depth slot from `batch_sort`'s monotonic depth
    /// assignment (Phase C.2.2). The vertex shader writes this into
    /// `position.z` so the depth-buffer's `GreaterEqual` test works
    /// correctly relative to surrounding v2 primitives. Legacy
    /// dispatch path leaves this at 0.0 (matching the pre-C.2.2
    /// behaviour where the WGSL hard-coded `0.0`).
    pub depth: f32,
    /// Padding to keep the block at a 16-byte multiple per UBO
    /// alignment (depth + pad = 16 bytes; total struct = 48 bytes).
    pub _padding: [f32; 3],
}

/// Uniform data for static vector graphic texture compositing.
///
/// The `depth` field carries the per-batch z value the v2 dispatch path
/// assigns from `batch_sort`'s monotonic depth slot. The vertex shader
/// writes it into `position.z` so the depth-buffer's `GreaterEqual` test
/// works correctly relative to surrounding v2 primitives (Phase C.2.1).
/// `_padding` keeps the struct at a 16-byte multiple per UBO alignment.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct StaticGraphicUniforms {
    /// NDC-space top-left (xy) and bottom-right (zw) of the composite quad.
    pub dest_rect_ndc: [f32; 4],
    /// UV-space top-left (xy) and bottom-right (zw) into the source texture.
    pub uv_rect: [f32; 4],
    /// Per-instance opacity in x; remaining channels are padding.
    pub opacity: [f32; 4],
    /// Per-instance tint, premultiplied: `tint.rgb` is the silhouette color,
    /// `tint.a` is the blend amount (0 = use texture unchanged, 1 = full
    /// silhouette in `tint.rgb`). The shader treats the texture sample as
    /// premultiplied alpha and blends `mix(sampled, vec4(tint.rgb * a, a),
    /// tint.a)` so multicolor artwork survives `tint.a == 0`.
    pub tint: [f32; 4],
    /// Per-primitive depth slot from `batch_sort`'s monotonic depth
    /// assignment. The vertex shader writes this into `position.z` so
    /// the depth-buffer's `GreaterEqual` test works correctly relative
    /// to surrounding v2 primitives.
    pub depth: f32,
    /// Padding to keep the block at a 16-byte multiple per UBO alignment
    /// (depth + pad = 16 bytes; total struct = 80 bytes).
    pub _padding: [f32; 3],
}

/// Unified vertex for the tessellation-based renderer's common atlas path.
///
/// Non-SDF shapes (rectangles with sharp corners, circles, lines, paths, text)
/// use this compact format. Rounded rectangles use [`RoundedRectVertex`] and a
/// dedicated analytic-SDF shader so text/path-heavy frames do not pay for
/// rounded-rect metadata on every vertex.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct UnifiedVertex {
    /// Position in pixel coordinates.
    pub position: [f32; 2],
    /// UV coordinates into the texture atlas.
    /// For solid colors: center of white pixel region
    /// For glyphs: actual glyph UV coordinates
    pub uv: [f32; 2],
    /// Vertex color (linear RGBA).
    /// Multiplied with texture sample in shader.
    pub color: [f32; 4],
    /// Per-vertex depth slot fed into `clip_position.z` by the vertex
    /// shader. Phase B.7.a wires the attribute through the pipeline so
    /// B.7.d can populate it from the per-batch depth resolved by
    /// `DrawOrderResolver`. Tessellation populates `0.0` everywhere
    /// today, which — paired with the depth attachment clearing to
    /// `0.0` and `CompareFunction::GreaterEqual` — passes every depth
    /// test for pixel-identical output to the pre-B.7.a render path.
    pub depth: f32,
}

impl UnifiedVertex {
    /// Sentinel value indicating no clipping should be applied.
    ///
    /// The renderer uses this while resolving draw batches. Since a valid clip
    /// rect always has `max_y > min_y`, a negative `max_y` reliably signals
    /// "no clip" even when clip rects have negative min_x/min_y (off-screen).
    pub const NO_CLIP: [f32; 4] = [-1.0, -1.0, -1.0, -1.0];

    pub const ATTRIBS: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![
        0 => Float32x2,   // position
        1 => Float32x2,   // uv
        2 => Float32x4,   // color
        3 => Float32,     // depth
    ];

    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Self>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &Self::ATTRIBS,
        }
    }

    /// Create a vertex for solid-colored geometry.
    /// Uses the white pixel UV from the atlas.
    #[inline]
    pub fn solid(
        position: [f32; 2],
        color: [f32; 4],
        white_uv: [f32; 2],
        _clip_rect: [f32; 4],
    ) -> Self {
        Self {
            position,
            uv: white_uv,
            color,
            depth: 0.0,
        }
    }

    /// Create a vertex for textured geometry (glyphs, images).
    #[inline]
    pub fn textured(
        position: [f32; 2],
        uv: [f32; 2],
        color: [f32; 4],
        _clip_rect: [f32; 4],
    ) -> Self {
        Self {
            position,
            uv,
            color,
            depth: 0.0,
        }
    }
}

/// Uniform data for the line-AA pipeline.
///
/// Bound at `@group(0) @binding(0)` alongside the viewport size. The
/// shader uses `inv_lut_range_half` to map per-fragment signed distance
/// `d` to the LUT texture coordinate `t = clamp(0.5 + d * inv, 0, 1)`.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct LineAAUniforms {
    /// Viewport size in physical pixels (xy) plus the raster-cache
    /// `origin_offset` (zw). Lanes [2..4] are `origin_offset_x,
    /// origin_offset_y`: the main pass passes `0.0, 0.0` (behaviour
    /// unchanged); the snapshot pass passes `-paint_bounds.origin`. See
    /// ADR-002. The 16-byte vec4 alignment is preserved by reusing the
    /// already-present padding lanes.
    pub viewport_size: [f32; 4],
    /// `1 / (2 * LINE_AA_LUT_RANGE)` for the d → texel mapping. The
    /// remaining lanes are reserved for future per-frame line-AA state.
    pub inv_lut_range_half: [f32; 4],
}

/// Vertex for the line-AA pipeline.
///
/// Stays separate from [`UnifiedVertex`] because lines need three
/// interpolated distance attributes (perpendicular + two caps) while
/// text and filled shapes should keep the smallest possible layout. A
/// future polyline path uses this same vertex format with an extra
/// dash-mask attribute packed into the unused lane of `d_caps_or_along`.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct LineAAVertex {
    /// Position in physical-pixel coordinates.
    pub position: [f32; 2],
    /// Vertex color (linear RGBA, premultiplied at composite).
    pub color: [f32; 4],
    /// Signed perpendicular distance from the line center, in physical
    /// pixels. Negative inside, zero on the geometric edge, positive in
    /// the LUT padding skirt.
    pub d_perp: f32,
    /// Signed distance to the start cap. Sign convention identical to
    /// `d_perp`: negative inside, positive in the skirt.
    pub d_cap_a: f32,
    /// Signed distance to the end cap.
    pub d_cap_b: f32,
    /// Per-vertex extra channel reserved for dash phase / mask in
    /// follow-up dashed-stroke work. Set to `0.0` for opaque strokes;
    /// the shader treats negative values as "no dash" and skips the
    /// dash gate.
    pub d_along: f32,
    /// Per-vertex depth slot fed into `clip_position.z` by the vertex
    /// shader. Phase B.7.b wires the attribute through the pipeline so
    /// B.7.d can populate it from the per-batch depth resolved by
    /// `DrawOrderResolver`. Tessellation populates `0.0` everywhere
    /// today, which — paired with the depth attachment clearing to
    /// `0.0` and `CompareFunction::GreaterEqual` — passes every depth
    /// test for pixel-identical output to the pre-B.7.b render path.
    pub depth: f32,
}

impl LineAAUniforms {
    /// Build the uniforms for a given viewport and LUT half-range.
    #[inline]
    #[must_use]
    pub fn new(viewport_width: f32, viewport_height: f32, inv_lut_range_half: f32) -> Self {
        Self {
            viewport_size: [viewport_width, viewport_height, 0.0, 0.0],
            inv_lut_range_half: [inv_lut_range_half, 0.0, 0.0, 0.0],
        }
    }
}

impl LineAAVertex {
    pub const ATTRIBS: [wgpu::VertexAttribute; 7] = wgpu::vertex_attr_array![
        0 => Float32x2,   // position
        1 => Float32x4,   // color
        2 => Float32,     // d_perp
        3 => Float32,     // d_cap_a
        4 => Float32,     // d_cap_b
        5 => Float32,     // d_along
        6 => Float32,     // depth
    ];

    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Self>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &Self::ATTRIBS,
        }
    }

    /// Build a line-AA vertex with no dash gating.
    #[inline]
    #[must_use]
    pub fn opaque(
        position: [f32; 2],
        color: [f32; 4],
        d_perp: f32,
        d_cap_a: f32,
        d_cap_b: f32,
    ) -> Self {
        Self {
            position,
            color,
            d_perp,
            d_cap_a,
            d_cap_b,
            d_along: -1.0,
            depth: 0.0,
        }
    }
}

/// Vertex for derivative-based path antialiasing.
///
/// Stays separate from [`UnifiedVertex`] because path AA needs an
/// additional signed-distance attribute carried through to the fragment
/// shader, while text and other unified geometry should keep the smallest
/// possible vertex layout. The shader interprets `signed_distance` as
/// physical-pixel distance from the path boundary (negative inside, zero
/// at the geometric edge, positive in the outer skirt) and computes
/// `coverage = 1.0 - smoothstep(-fwidth(d), fwidth(d), d)`.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct PathAAVertex {
    /// Position in physical-pixel coordinates.
    pub position: [f32; 2],
    /// Vertex color (linear RGBA, premultiplied at composite).
    pub color: [f32; 4],
    /// Signed distance to the path boundary in physical pixels. Negative
    /// inside the path, zero on the geometric edge, positive in the AA
    /// skirt. The fragment shader passes `fwidth(d)` to `smoothstep` so
    /// coverage adapts to screen-space transform.
    pub signed_distance: f32,
    /// Per-vertex depth slot fed into `clip_position.z` by the vertex
    /// shader. Phase B.7.b wires the attribute through the pipeline so
    /// B.7.d can populate it from the per-batch depth resolved by
    /// `DrawOrderResolver`. Tessellation populates `0.0` everywhere
    /// today, which — paired with the depth attachment clearing to
    /// `0.0` and `CompareFunction::GreaterEqual` — passes every depth
    /// test for pixel-identical output to the pre-B.7.b render path.
    pub depth: f32,
}

impl PathAAVertex {
    pub const ATTRIBS: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![
        0 => Float32x2,   // position
        1 => Float32x4,   // color
        2 => Float32,     // signed_distance
        3 => Float32,     // depth
    ];

    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Self>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &Self::ATTRIBS,
        }
    }

    /// Build a path-AA vertex.
    #[inline]
    #[must_use]
    pub fn new(position: [f32; 2], color: [f32; 4], signed_distance: f32) -> Self {
        Self {
            position,
            color,
            signed_distance,
            depth: 0.0,
        }
    }
}

/// Vertex for analytic rounded-rectangle coverage.
///
/// This stays separate from [`UnifiedVertex`] because rounded rectangles need
/// SDF metadata while text, paths, circles, and lines should keep the smallest
/// possible vertex layout and interpolation set.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct RoundedRectVertex {
    /// Position in pixel coordinates.
    pub position: [f32; 2],
    /// Vertex color (linear RGBA).
    pub color: [f32; 4],
    /// SDF bounds in pixel coordinates: left, top, right, bottom.
    pub rect: [f32; 4],
    /// Corner radii in pixel coordinates: top-left, top-right, bottom-right,
    /// bottom-left.
    pub radii: [f32; 4],
    /// `x`: kind (`1` fill, `2` stroke, `3` inset), `y`: stroke width.
    pub params: [f32; 2],
    /// Secondary rounded-rect SDF bounds. Used by inset rings as the inner edge.
    pub secondary_rect: [f32; 4],
    /// Secondary rounded-rect radii. Used by inset rings as the inner edge.
    pub secondary_radii: [f32; 4],
    /// Per-vertex depth slot fed into `clip_position.z` by the vertex
    /// shader. Phase B.7.b wires the attribute through the pipeline so
    /// B.7.d can populate it from the per-batch depth resolved by
    /// `DrawOrderResolver`. Tessellation populates `0.0` everywhere
    /// today, which — paired with the depth attachment clearing to
    /// `0.0` and `CompareFunction::GreaterEqual` — passes every depth
    /// test for pixel-identical output to the pre-B.7.b render path.
    pub depth: f32,
}

impl RoundedRectVertex {
    pub const SDF_ROUNDED_FILL: f32 = 1.0;
    pub const SDF_ROUNDED_STROKE: f32 = 2.0;
    pub const SDF_ROUNDED_INSET: f32 = 3.0;
    pub const NO_SECONDARY_RECT: [f32; 4] = [0.0; 4];
    pub const NO_SECONDARY_RADII: [f32; 4] = [0.0; 4];

    pub const ATTRIBS: [wgpu::VertexAttribute; 8] = wgpu::vertex_attr_array![
        0 => Float32x2,   // position
        1 => Float32x4,   // color
        2 => Float32x4,   // SDF rect
        3 => Float32x4,   // SDF radii
        4 => Float32x2,   // SDF params
        5 => Float32x4,   // Secondary SDF rect
        6 => Float32x4,   // Secondary SDF radii
        7 => Float32,     // depth
    ];

    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Self>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &Self::ATTRIBS,
        }
    }

    #[inline]
    pub fn rounded_rect(
        position: [f32; 2],
        color: [f32; 4],
        rect: [f32; 4],
        radii: [f32; 4],
        kind: f32,
        stroke_width: f32,
    ) -> Self {
        Self {
            position,
            color,
            rect,
            radii,
            params: [kind, stroke_width.max(0.0)],
            secondary_rect: Self::NO_SECONDARY_RECT,
            secondary_radii: Self::NO_SECONDARY_RADII,
            depth: 0.0,
        }
    }

    #[inline]
    pub fn inset(
        position: [f32; 2],
        color: [f32; 4],
        outer_rect: [f32; 4],
        outer_radii: [f32; 4],
        inner_rect: [f32; 4],
        inner_radii: [f32; 4],
    ) -> Self {
        Self {
            position,
            color,
            rect: outer_rect,
            radii: outer_radii,
            params: [Self::SDF_ROUNDED_INSET, 0.0],
            secondary_rect: inner_rect,
            secondary_radii: inner_radii,
            depth: 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_uniforms_size() {
        assert_eq!(std::mem::size_of::<Uniforms>(), 16); // 2*4 + 2*4 = 16 bytes
    }

    #[test]
    fn static_graphic_uniforms_match_wgsl_layout() {
        // Phase C.2.1: added `depth: f32` + `[f32; 3]` padding, growing
        // the struct from 64 to 80 bytes (still a 16-byte multiple).
        assert_eq!(std::mem::size_of::<StaticGraphicUniforms>(), 80);
        assert_eq!(std::mem::align_of::<StaticGraphicUniforms>(), 4);
    }

    #[test]
    fn test_unified_vertex_size() {
        // 2 (position) + 2 (uv) + 4 (color) + 1 (depth) f32 lanes = 36 bytes.
        // Phase B.7.a added the `depth` lane.
        assert_eq!(std::mem::size_of::<UnifiedVertex>(), 36);
    }

    #[test]
    fn test_rounded_rect_vertex_size() {
        // 2 (position) + 4 (color) + 4 (rect) + 4 (radii) + 2 (params)
        //   + 4 (secondary_rect) + 4 (secondary_radii) + 1 (depth)
        //   = 25 f32 lanes = 100 bytes.
        // Phase B.7.b added the `depth` lane.
        assert_eq!(std::mem::size_of::<RoundedRectVertex>(), 100);
    }

    #[test]
    fn test_unified_vertex_solid() {
        let white_uv = [0.001, 0.001];
        let clip = [10.0, 20.0, 300.0, 400.0];
        let v = UnifiedVertex::solid([100.0, 200.0], [1.0, 0.0, 0.0, 1.0], white_uv, clip);
        assert_eq!(v.position, [100.0, 200.0]);
        assert_eq!(v.uv, white_uv);
        assert_eq!(v.color, [1.0, 0.0, 0.0, 1.0]);
        // Phase B.7.a: depth defaults to 0.0 until B.7.d wires the
        // per-batch depth from `DrawOrderResolver`.
        assert_eq!(v.depth, 0.0);
        assert_eq!(clip, [10.0, 20.0, 300.0, 400.0]);
    }

    #[test]
    fn test_unified_vertex_textured() {
        let clip = [0.0, 0.0, 800.0, 600.0];
        let v = UnifiedVertex::textured([50.0, 75.0], [0.25, 0.5], [0.0, 1.0, 0.0, 0.8], clip);
        assert_eq!(v.position, [50.0, 75.0]);
        assert_eq!(v.uv, [0.25, 0.5]);
        assert_eq!(v.color, [0.0, 1.0, 0.0, 0.8]);
        // Phase B.7.a: depth defaults to 0.0 until B.7.d wires the
        // per-batch depth from `DrawOrderResolver`.
        assert_eq!(v.depth, 0.0);
        assert_eq!(clip, [0.0, 0.0, 800.0, 600.0]);
    }

    #[test]
    fn test_no_clip_sentinel() {
        assert_eq!(UnifiedVertex::NO_CLIP, [-1.0, -1.0, -1.0, -1.0]);
    }

    #[test]
    fn test_rounded_rect_vertex_metadata() {
        let v = RoundedRectVertex::rounded_rect(
            [2.0, 3.0],
            [1.0, 1.0, 1.0, 1.0],
            [10.0, 20.0, 110.0, 70.0],
            [8.0, 9.0, 10.0, 11.0],
            RoundedRectVertex::SDF_ROUNDED_STROKE,
            1.5,
        );

        assert_eq!(v.position, [2.0, 3.0]);
        assert_eq!(v.rect, [10.0, 20.0, 110.0, 70.0]);
        assert_eq!(v.radii, [8.0, 9.0, 10.0, 11.0]);
        assert_eq!(v.params, [RoundedRectVertex::SDF_ROUNDED_STROKE, 1.5]);
    }

    #[test]
    fn test_rounded_rect_inset_sdf_metadata() {
        let v = RoundedRectVertex::inset(
            [2.0, 3.0],
            [1.0, 1.0, 1.0, 1.0],
            [10.0, 20.0, 110.0, 70.0],
            [8.0, 9.0, 10.0, 11.0],
            [12.0, 23.0, 107.0, 66.0],
            [6.0, 7.0, 8.0, 9.0],
        );

        assert_eq!(v.rect, [10.0, 20.0, 110.0, 70.0]);
        assert_eq!(v.radii, [8.0, 9.0, 10.0, 11.0]);
        assert_eq!(v.params, [RoundedRectVertex::SDF_ROUNDED_INSET, 0.0]);
        assert_eq!(v.secondary_rect, [12.0, 23.0, 107.0, 66.0]);
        assert_eq!(v.secondary_radii, [6.0, 7.0, 8.0, 9.0]);
    }

    #[test]
    fn test_shader_engine_uniforms_size() {
        // Phase C.2.2: added `depth: f32` + `[f32; 3]` padding, growing
        // the struct from 32 to 48 bytes (still a 16-byte multiple).
        // dest_rect_ndc(16) + uv_rect(16) + depth(4) + _padding(12) = 48 bytes.
        assert_eq!(std::mem::size_of::<ShaderEngineUniforms>(), 48);
    }

    #[test]
    fn test_blur_uniforms_size() {
        // texel_size(8) + radius(4) + direction(4)
        //   + dest_min_ndc(8) + dest_max_ndc(8)
        //   + uv_min(8) + uv_max(8)
        //   + corner_radii_px(16)
        //   + dest_size_px(8) + _pad(8)
        //   = 80 bytes, multiple of 16.
        assert_eq!(std::mem::size_of::<BlurUniforms>(), 80);
    }

    #[test]
    fn line_aa_uniforms_layout_is_16_aligned() {
        assert_eq!(std::mem::size_of::<LineAAUniforms>(), 32);
        assert_eq!(std::mem::align_of::<LineAAUniforms>(), 4);
    }

    #[test]
    fn line_aa_vertex_size_matches_attribs() {
        // 2 (position) + 4 (color) + 4 (d_perp/d_cap_a/d_cap_b/d_along)
        //   + 1 (depth) = 11 f32 lanes = 44 bytes.
        // Phase B.7.b added the `depth` lane.
        assert_eq!(std::mem::size_of::<LineAAVertex>(), 44);
    }

    #[test]
    fn line_aa_uniforms_round_trip() {
        let u = LineAAUniforms::new(1024.0, 768.0, 1.0 / 3.0);
        assert_eq!(u.viewport_size, [1024.0, 768.0, 0.0, 0.0]);
        assert!((u.inv_lut_range_half[0] - 1.0 / 3.0).abs() < 1e-6);
    }

    #[test]
    fn path_aa_vertex_size_is_32_bytes() {
        // 2*4 (position) + 4*4 (color) + 4 (signed_distance) + 4 (depth)
        //   = 32 bytes. Phase B.7.b added the `depth` lane.
        assert_eq!(std::mem::size_of::<PathAAVertex>(), 32);
    }

    #[test]
    fn path_aa_vertex_new_round_trips_fields() {
        let v = PathAAVertex::new([3.5, 4.25], [0.1, 0.2, 0.3, 0.9], -0.75);
        assert_eq!(v.position, [3.5, 4.25]);
        assert_eq!(v.color, [0.1, 0.2, 0.3, 0.9]);
        assert!((v.signed_distance - -0.75).abs() < 1e-6);
    }

    #[test]
    fn line_aa_vertex_opaque_clears_dash_channel() {
        let v = LineAAVertex::opaque([10.0, 20.0], [1.0, 0.0, 0.0, 1.0], -0.5, 0.2, 0.3);
        assert_eq!(v.position, [10.0, 20.0]);
        assert_eq!(v.color, [1.0, 0.0, 0.0, 1.0]);
        assert!((v.d_perp - -0.5).abs() < 1e-6);
        assert!((v.d_cap_a - 0.2).abs() < 1e-6);
        assert!((v.d_cap_b - 0.3).abs() < 1e-6);
        assert!(v.d_along < 0.0, "opaque vertices disable dash gating");
    }
}
