//! Shader sources for GPU rendering.

/// WGSL shader source for unified tessellation-based rendering.
/// This shader handles the common atlas-backed geometry path.
pub const UNIFIED_SHADER: &str = include_str!("../shaders/unified.wgsl");

/// Analytic rounded-rectangle shader for fills, strokes, and inset rings.
pub const ROUNDED_RECT_SHADER: &str = include_str!("../shaders/rounded_rect.wgsl");

/// Separable Gaussian blur + composite shader, used by [`GroupEffect::Blur`]
/// (`crate::render::GroupEffect::Blur`) when the renderer composites a
/// blurred subtree.
pub const BLUR_SHADER: &str = include_str!("../shaders/blur.wgsl");

/// Dedicated textured composite shader for resolved static vector graphics.
pub const STATIC_GRAPHIC_SHADER: &str = include_str!("../shaders/static_graphic.wgsl");

/// Shader-side line / stroke antialiasing via a 1-D Gaussian coverage LUT.
pub const LINE_AA_SHADER: &str = include_str!("../shaders/line_aa.wgsl");

/// Derivative-based path antialiasing using `smoothstep(fwidth(d))` for
/// fills and stroked path skirts.
pub const PATH_AA_SHADER: &str = include_str!("../shaders/path_aa.wgsl");
