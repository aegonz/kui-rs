//! Custom WGSL shader registry.
//!
//! Application code registers shader sources + a uniform schema at
//! `App` construction time and receives a [`ShaderId`]. The registry
//! is sealed when `App::run()` is called and handed to the device's
//! `PipelineSet`, which builds one `RenderPipeline` per id and target
//! format, off the frame path.
//!
//! This module is pure Rust — it owns shader sources, schemas, uniform
//! byte layouts, and per-shader uniform value containers, but never
//! touches `wgpu`. That keeps the std140 alignment logic testable in
//! isolation; see the unit tests at the bottom of the file.
//!
//! # Std140-ish uniform layout
//!
//! User uniforms are packed into a single uniform-buffer block in
//! field-declaration order. Each kind has a size and alignment:
//!
//! | Kind  | Size | Alignment |
//! |-------|------|-----------|
//! | Float | 4    | 4         |
//! | Vec2  | 8    | 8         |
//! | Vec4  | 16   | 16        |
//! | Mat3  | 48   | 16        |
//! | Pad   | n    | 4         |
//!
//! `Mat3` is laid out as three `vec4` columns (matching WGSL's
//! `mat3x3<f32>` storage). The final block size is padded up to a
//! multiple of 16 bytes so the uniform buffer satisfies the
//! `min_uniform_buffer_offset_alignment` requirement of every common
//! wgpu backend.
//!
//! Misaligned fields are rejected at registration time. If a `Vec4`
//! follows a `Float` without an explicit [`UniformKind::Pad`], the
//! schema validation panics with a descriptive message — silent
//! misalignment is the worst failure mode for shaders.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Opaque identifier issued by [`ShaderRegistry::register`].
///
/// `ShaderId` is `Copy` and round-trips losslessly through hashing
/// and equality — it's a stable index into the sealed registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShaderId(u32);

impl ShaderId {
    /// Raw index in the registry. Useful for serialization or for
    /// using `ShaderId` as a key in a `HashMap`.
    #[inline]
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// Source code for a user shader.
///
/// Today only WGSL is supported. The variant exists so future
/// backends (SPIR-V, naga-IR) can be added without breaking
/// the public API.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ShaderSource {
    /// Raw WGSL source. The renderer prepends an auto-generated
    /// `struct UserUniforms { … }` declaration matching the schema,
    /// then compiles via `wgpu::Device::create_shader_module()`.
    Wgsl(&'static str),
}

/// Whether the shader paints a region or transforms a captured
/// subtree.
///
/// Pinning the flavor at registration time decides the pipeline
/// layout: paint shaders bind only user uniforms, effect shaders
/// also bind a source texture + sampler at `@group(2)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShaderFlavor {
    /// Paints a rectangular region. No input texture is bound.
    /// Used via `Primitive::Shader`.
    Paint,
    /// Transforms a subtree captured to a scratch texture. The
    /// scratch texture is bound at `@group(2) @binding(0)`,
    /// sampler at `@group(2) @binding(1)`. Used via
    /// `GroupEffect::Shader`.
    Effect,
}

/// Type tag for a single uniform field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UniformKind {
    /// Single `f32` (size = 4, alignment = 4).
    Float,
    /// `vec2<f32>` (size = 8, alignment = 8).
    Vec2,
    /// `vec4<f32>` (size = 16, alignment = 16).
    Vec4,
    /// `mat3x3<f32>` laid out as 3 vec4 columns
    /// (size = 48, alignment = 16).
    Mat3,
    /// Explicit `n`-byte padding. No WGSL field is emitted for this
    /// entry; the bytes are skipped in the uniform buffer. Useful
    /// when a Float must be followed by a Vec4 without rearranging
    /// the user's struct.
    Pad(u32),
}

impl UniformKind {
    /// Size in bytes of the field's payload.
    #[inline]
    #[must_use]
    pub const fn size(self) -> u32 {
        match self {
            Self::Float => 4,
            Self::Vec2 => 8,
            Self::Vec4 => 16,
            Self::Mat3 => 48,
            Self::Pad(n) => n,
        }
    }

    /// Required alignment of the field's start offset.
    #[inline]
    #[must_use]
    pub const fn alignment(self) -> u32 {
        match self {
            Self::Float | Self::Pad(_) => 4,
            Self::Vec2 => 8,
            Self::Vec4 | Self::Mat3 => 16,
        }
    }

    /// WGSL type name for code-generated struct fields. `Pad` returns
    /// `None` since padding emits no WGSL field.
    #[must_use]
    pub const fn wgsl_type(self) -> Option<&'static str> {
        match self {
            Self::Float => Some("f32"),
            Self::Vec2 => Some("vec2<f32>"),
            Self::Vec4 => Some("vec4<f32>"),
            Self::Mat3 => Some("mat3x3<f32>"),
            Self::Pad(_) => None,
        }
    }
}

/// A single named entry in a [`ShaderSchema`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UniformField {
    /// Field name. Must match the WGSL struct field name exactly.
    /// For [`UniformKind::Pad`], the name is unused.
    pub name: &'static str,
    /// Field type.
    pub kind: UniformKind,
}

impl UniformField {
    /// Convenience constructor.
    #[must_use]
    pub const fn new(name: &'static str, kind: UniformKind) -> Self {
        Self { name, kind }
    }
}

/// Compile-time description of a shader's uniform block and flavor.
///
/// Pass to [`ShaderRegistry::register`] to obtain a [`ShaderId`].
/// The schema is consumed and stored in the registry; subsequent
/// `ShaderUniforms::new` calls use the layout for typed value sets.
#[derive(Debug, Clone)]
pub struct ShaderSchema {
    pub flavor: ShaderFlavor,
    pub uniforms: Vec<UniformField>,
}

impl ShaderSchema {
    /// Convenience constructor for an empty-uniform schema.
    #[must_use]
    pub const fn paint() -> Self {
        Self {
            flavor: ShaderFlavor::Paint,
            uniforms: Vec::new(),
        }
    }

    /// Convenience constructor for an empty-uniform effect schema.
    #[must_use]
    pub const fn effect() -> Self {
        Self {
            flavor: ShaderFlavor::Effect,
            uniforms: Vec::new(),
        }
    }

    /// Append a uniform field. Builder-style.
    #[must_use]
    pub fn with(mut self, field: UniformField) -> Self {
        self.uniforms.push(field);
        self
    }

    /// Append a typed uniform field. Builder-style.
    #[must_use]
    pub fn with_uniform(self, name: &'static str, kind: UniformKind) -> Self {
        self.with(UniformField::new(name, kind))
    }
}

/// Per-field positional information computed from a schema.
///
/// Stored alongside the field's name + kind so callers can resolve
/// either by name (linear scan) or by index (constant time).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LayoutField {
    pub name: &'static str,
    pub kind: UniformKind,
    pub offset: u32,
}

/// Frozen uniform-block layout. Once a schema is registered the layout
/// is wrapped in an `Arc` and shared with every [`ShaderUniforms`]
/// instance for that shader.
#[derive(Debug)]
pub struct ShaderLayout {
    fields: Box<[LayoutField]>,
    total_size: u32,
}

impl ShaderLayout {
    /// Total size of the uniform block in bytes, padded up to a
    /// 16-byte multiple for UBO compliance.
    #[inline]
    #[must_use]
    pub const fn total_size(&self) -> u32 {
        self.total_size
    }

    /// Field descriptors in declaration order.
    #[inline]
    #[must_use]
    pub fn fields(&self) -> &[LayoutField] {
        &self.fields
    }

    /// Find a field by name. Returns `None` if no field matches.
    /// `Pad` entries are skipped — they have no name.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<&LayoutField> {
        self.fields
            .iter()
            .find(|f| !matches!(f.kind, UniformKind::Pad(_)) && f.name == name)
    }

    /// Compute a layout from a schema, panicking on alignment errors.
    ///
    /// Each field's offset is the next multiple of its alignment ≥
    /// the running offset. If that bump would overlap with the
    /// previous field's payload, we panic — the user must insert an
    /// explicit `UniformKind::Pad` to make the gap visible.
    ///
    /// # Panics
    ///
    /// Panics if a field's required alignment cannot be satisfied
    /// without leaving an implicit gap. The panic message names the
    /// offending field and the inserted-padding size needed.
    #[must_use]
    pub fn from_schema(schema: &ShaderSchema) -> Self {
        let mut fields = Vec::with_capacity(schema.uniforms.len());
        let mut cursor: u32 = 0;
        for (idx, field) in schema.uniforms.iter().enumerate() {
            let kind = field.kind;
            let aligned = align_up(cursor, kind.alignment());
            if aligned != cursor && !matches!(kind, UniformKind::Pad(_)) {
                let gap = aligned - cursor;
                panic!(
                    "ShaderSchema field #{idx} ({name}, {kind:?}) needs alignment {al} \
                     but cursor is at offset {cursor}; insert an explicit \
                     UniformKind::Pad({gap}) before this field to make the {gap}-byte gap visible.",
                    name = field.name,
                    al = kind.alignment(),
                );
            }
            fields.push(LayoutField {
                name: field.name,
                kind,
                offset: aligned,
            });
            cursor = aligned + kind.size();
        }
        let total_size = align_up(cursor, 16).max(16);
        Self {
            fields: fields.into_boxed_slice(),
            total_size,
        }
    }
}

#[inline]
const fn align_up(value: u32, align: u32) -> u32 {
    value.div_ceil(align) * align
}

/// Generate the WGSL `struct UserUniforms { … }` block matching the
/// layout. Returned source is prepended to the user's shader by the
/// registry so the user can't desync field names/types from the
/// schema.
///
/// `Pad` entries produce explicit `@align`-padded filler fields named
/// `_pad_N` so they participate in WGSL's offset accounting. A schema
/// with zero non-pad fields emits a single unused `_placeholder` u32 —
/// WGSL rejects empty structs, but the engine still binds a 16-byte
/// placeholder uniform buffer so the bind group stays valid.
#[must_use]
pub fn emit_user_uniforms_wgsl(layout: &ShaderLayout) -> String {
    let mut out = String::from("struct UserUniforms {\n");
    let mut pad_idx = 0usize;
    let mut emitted_field = false;
    for field in layout.fields() {
        match field.kind {
            UniformKind::Pad(n) => {
                // Emit padding as an array<u32, n/4>, aligned to 4.
                // n is always a multiple of 4 because pad alignment
                // is 4 (see `UniformKind::alignment`).
                let words = n / 4;
                use std::fmt::Write;
                let _ = writeln!(
                    out,
                    "    @align({al}) _pad_{i}: array<u32, {w}>,",
                    al = 4,
                    i = pad_idx,
                    w = words,
                );
                pad_idx += 1;
                emitted_field = true;
            }
            kind => {
                let ty = kind.wgsl_type().expect("non-pad has a WGSL type");
                use std::fmt::Write;
                let _ = writeln!(
                    out,
                    "    @align({al}) {name}: {ty},",
                    al = kind.alignment(),
                    name = field.name,
                );
                emitted_field = true;
            }
        }
    }
    if !emitted_field {
        out.push_str("    _placeholder: u32,\n");
    }
    out.push_str("};\n");
    out
}

/// Internal record kept for each registered shader.
#[derive(Debug, Clone)]
pub struct RegisteredShader {
    pub name: &'static str,
    pub flavor: ShaderFlavor,
    pub source: ShaderSource,
    pub layout: Arc<ShaderLayout>,
}

impl RegisteredShader {
    /// Concatenate the auto-generated engine preamble, the user-uniform
    /// struct, and the user-provided source so the compiled module sees
    /// the complete WGSL program.
    ///
    /// The renderer calls this once per shader at pipeline-compile time.
    #[must_use]
    pub fn full_wgsl_source(&self) -> String {
        let ShaderSource::Wgsl(src) = self.source;
        let mut out = String::with_capacity(1024 + src.len());
        out.push_str(engine_preamble_wgsl(self.flavor));
        out.push('\n');
        out.push_str(&emit_user_uniforms_wgsl(&self.layout));
        out.push('\n');
        out.push_str(src);
        out
    }
}

/// Engine-side WGSL preamble shared by every user shader.
///
/// Provides the `EngineUniforms` block (bound at `@group(0) @binding(0)`),
/// the `VertexOutput` struct, and a `vs_paint` / `vs_effect` vertex skeleton
/// that emits a fullscreen quad at `engine.dest_rect_ndc` with the canonical
/// UV pattern from `engine.uv_rect`. The user shader only needs to provide
/// the matching fragment entry point.
///
/// For effect-flavor shaders the preamble additionally declares the source
/// texture and sampler bound at `@group(2)`. (Effect-flavor GPU rendering
/// is wired through pipeline creation today and bound at draw time when
/// the scratch-texture path lands — the preamble keeps the WGSL valid
/// for the eventual compile.)
#[must_use]
pub const fn engine_preamble_wgsl(flavor: ShaderFlavor) -> &'static str {
    match flavor {
        ShaderFlavor::Paint => ENGINE_PREAMBLE_PAINT,
        ShaderFlavor::Effect => ENGINE_PREAMBLE_EFFECT,
    }
}

const ENGINE_PREAMBLE_PAINT: &str = "\
struct EngineUniforms {
    dest_rect_ndc: vec4<f32>,
    uv_rect: vec4<f32>,
    // Phase C.2.2: per-primitive depth slot from `batch_sort`. Written
    // into `position.z` so the depth-buffer's `GreaterEqual` test works
    // correctly relative to surrounding v2 primitives. Padded with three
    // scalar f32 (not `vec3<f32>`) to match the Rust `[f32; 3]` padding
    // exactly — WGSL `vec3<f32>` would force a 16-byte alignment that
    // bumps the struct size from 48 to 64, mismatching the Rust upload.
    depth: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
};
@group(0) @binding(0) var<uniform> engine: EngineUniforms;

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_paint(@builtin(vertex_index) vid: u32) -> VertexOutput {
    let quad = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let uv01 = quad[vid];
    let ndc = mix(engine.dest_rect_ndc.xy, engine.dest_rect_ndc.zw, uv01);
    var out: VertexOutput;
    out.clip_position = vec4<f32>(ndc.x, -ndc.y, engine.depth, 1.0);
    out.uv = mix(engine.uv_rect.xy, engine.uv_rect.zw, uv01);
    return out;
}
";

const ENGINE_PREAMBLE_EFFECT: &str = "\
struct EngineUniforms {
    dest_rect_ndc: vec4<f32>,
    uv_rect: vec4<f32>,
    // Phase C.2.2: per-primitive depth slot from `batch_sort`. Written
    // into `position.z` so the depth-buffer's `GreaterEqual` test works
    // correctly relative to surrounding v2 primitives. Padded with three
    // scalar f32 (not `vec3<f32>`) to match the Rust `[f32; 3]` padding
    // exactly — WGSL `vec3<f32>` would force a 16-byte alignment that
    // bumps the struct size from 48 to 64, mismatching the Rust upload.
    //
    // The effect-flavor composite quad's depth attribution from the
    // batch_sort path is tracked as a separate follow-up (C.1.2.5);
    // today this stays at 0.0 even under v2 dispatch, matching the
    // pre-C.2.2 behaviour. The layout is still needed so the WGSL
    // binding size matches the Rust upload's 48 bytes.
    depth: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
};
@group(0) @binding(0) var<uniform> engine: EngineUniforms;

@group(2) @binding(0) var src_texture: texture_2d<f32>;
@group(2) @binding(1) var src_sampler: sampler;

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_effect(@builtin(vertex_index) vid: u32) -> VertexOutput {
    let quad = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let uv01 = quad[vid];
    let ndc = mix(engine.dest_rect_ndc.xy, engine.dest_rect_ndc.zw, uv01);
    var out: VertexOutput;
    out.clip_position = vec4<f32>(ndc.x, -ndc.y, engine.depth, 1.0);
    out.uv = mix(engine.uv_rect.xy, engine.uv_rect.zw, uv01);
    return out;
}
";

/// Application-level registry of user shaders.
///
/// Constructed empty inside `App::new()`. Shaders are added via
/// `App::register_shader` (which forwards to [`Self::register`]).
/// When `App::run()` is called the registry is wrapped in an `Arc`
/// owned by the device's `PipelineSet`, which builds one
/// `RenderPipeline` per shader and target format, off the frame path.
#[derive(Debug, Default, Clone)]
pub struct ShaderRegistry {
    entries: Vec<RegisteredShader>,
}

impl ShaderRegistry {
    /// Create an empty registry.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Number of registered shaders.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the registry has no entries.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// All registered shaders in insertion order.
    #[inline]
    #[must_use]
    pub fn entries(&self) -> &[RegisteredShader] {
        &self.entries
    }

    /// Every registered shader's id, in registration order. The device's
    /// `PipelineSet` builds one pipeline per id and format.
    #[must_use]
    pub fn ids(&self) -> impl ExactSizeIterator<Item = ShaderId> {
        (0..self.entries.len() as u32).map(ShaderId)
    }

    /// Look up a shader by id.
    ///
    /// # Panics
    ///
    /// Panics if `id` was not issued by this registry — `ShaderId`
    /// is opaque and can only be obtained from [`Self::register`],
    /// so a mismatch indicates a logic bug.
    #[must_use]
    pub fn lookup(&self, id: ShaderId) -> &RegisteredShader {
        &self.entries[id.0 as usize]
    }

    /// Register a shader, returning the id.
    ///
    /// Schema validation runs eagerly: misaligned fields panic here
    /// (see [`ShaderLayout::from_schema`]), not at draw time. The
    /// returned id is stable for the lifetime of the registry.
    pub fn register(
        &mut self,
        name: &'static str,
        source: ShaderSource,
        schema: ShaderSchema,
    ) -> ShaderId {
        let layout = Arc::new(ShaderLayout::from_schema(&schema));
        let id = ShaderId(self.entries.len() as u32);
        self.entries.push(RegisteredShader {
            name,
            flavor: schema.flavor,
            source,
            layout,
        });
        id
    }
}

/// Per-instance uniform values for a registered shader.
///
/// Construct via [`ShaderUniforms::new`], populate with `set_float`,
/// `set_vec2`, `set_vec4`, `set_mat3` (or their `_at` index-based
/// counterparts for hot paths), and hand the value to either
/// `Primitive::Shader` or `GroupEffect::Shader`.
///
/// `PartialEq` and `Hash` are deterministic regardless of the order
/// in which fields were set — the underlying byte buffer is written
/// at fixed offsets, so logical equality is bit-equality on the
/// buffer plus pointer-equality on the layout `Arc`.
#[derive(Clone)]
pub struct ShaderUniforms {
    layout: Arc<ShaderLayout>,
    bytes: Vec<u8>,
}

impl ShaderUniforms {
    /// Construct a zero-initialized uniform block for `layout`.
    #[must_use]
    pub fn new(layout: Arc<ShaderLayout>) -> Self {
        let bytes = vec![0u8; layout.total_size() as usize];
        Self { layout, bytes }
    }

    /// Layout shared with the originating registry entry.
    #[inline]
    #[must_use]
    pub fn layout(&self) -> &Arc<ShaderLayout> {
        &self.layout
    }

    /// Raw uniform-block bytes — what the renderer uploads to wgpu.
    /// Length always equals `layout.total_size()`.
    #[inline]
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Set a `Float` field by name.
    ///
    /// # Panics
    ///
    /// Panics if the field doesn't exist or has the wrong kind.
    /// Programmer-error path; surfaces during development.
    pub fn set_float(&mut self, name: &str, value: f32) {
        let field = self.expect_field(name, UniformKind::Float);
        self.write_floats(field.offset, &[value]);
    }

    /// Set a `Vec2` field by name.
    pub fn set_vec2(&mut self, name: &str, value: [f32; 2]) {
        let field = self.expect_field(name, UniformKind::Vec2);
        self.write_floats(field.offset, &value);
    }

    /// Set a `Vec4` field by name.
    pub fn set_vec4(&mut self, name: &str, value: [f32; 4]) {
        let field = self.expect_field(name, UniformKind::Vec4);
        self.write_floats(field.offset, &value);
    }

    /// Set a `Mat3` field by name. The 9 values are written as three
    /// vec4 columns (column-major), each column's `.w` is zeroed.
    pub fn set_mat3(&mut self, name: &str, columns: [[f32; 3]; 3]) {
        let field = self.expect_field(name, UniformKind::Mat3);
        for (i, col) in columns.iter().enumerate() {
            let col_offset = field.offset + (i as u32) * 16;
            self.write_floats(col_offset, col);
            // Zero the implicit `.w` so the buffer is fully defined.
            self.write_floats(col_offset + 12, &[0.0]);
        }
    }

    /// Set a `Float` field by its index in the layout. Skips the
    /// name lookup — used in hot paths where the schema is known.
    pub fn set_float_at(&mut self, index: usize, value: f32) {
        let field = self.expect_field_at(index, UniformKind::Float);
        self.write_floats(field.offset, &[value]);
    }

    /// Set a `Vec2` field by index.
    pub fn set_vec2_at(&mut self, index: usize, value: [f32; 2]) {
        let field = self.expect_field_at(index, UniformKind::Vec2);
        self.write_floats(field.offset, &value);
    }

    /// Set a `Vec4` field by index.
    pub fn set_vec4_at(&mut self, index: usize, value: [f32; 4]) {
        let field = self.expect_field_at(index, UniformKind::Vec4);
        self.write_floats(field.offset, &value);
    }

    /// Read a `Float` back. Useful for tests.
    #[must_use]
    pub fn get_float(&self, name: &str) -> f32 {
        let field = self.expect_field(name, UniformKind::Float);
        self.read_float(field.offset)
    }

    /// Read a `Vec2` back.
    #[must_use]
    pub fn get_vec2(&self, name: &str) -> [f32; 2] {
        let field = self.expect_field(name, UniformKind::Vec2);
        [
            self.read_float(field.offset),
            self.read_float(field.offset + 4),
        ]
    }

    /// Read a `Vec4` back.
    #[must_use]
    pub fn get_vec4(&self, name: &str) -> [f32; 4] {
        let field = self.expect_field(name, UniformKind::Vec4);
        [
            self.read_float(field.offset),
            self.read_float(field.offset + 4),
            self.read_float(field.offset + 8),
            self.read_float(field.offset + 12),
        ]
    }

    fn expect_field(&self, name: &str, expected: UniformKind) -> LayoutField {
        let field = self.layout.find(name).unwrap_or_else(|| {
            panic!(
                "ShaderUniforms: unknown field {name:?} (known: {known:?})",
                known = self
                    .layout
                    .fields()
                    .iter()
                    .filter(|f| !matches!(f.kind, UniformKind::Pad(_)))
                    .map(|f| f.name)
                    .collect::<Vec<_>>(),
            )
        });
        assert!(
            kind_matches(field.kind, expected),
            "ShaderUniforms: field {name:?} has kind {actual:?}, not {expected:?}",
            actual = field.kind,
        );
        *field
    }

    fn expect_field_at(&self, index: usize, expected: UniformKind) -> LayoutField {
        let field = self.layout.fields().get(index).unwrap_or_else(|| {
            panic!(
                "ShaderUniforms: field index {index} out of range (len {len})",
                len = self.layout.fields().len(),
            )
        });
        assert!(
            kind_matches(field.kind, expected),
            "ShaderUniforms: field #{index} has kind {actual:?}, not {expected:?}",
            actual = field.kind,
        );
        *field
    }

    fn write_floats(&mut self, offset: u32, values: &[f32]) {
        let start = offset as usize;
        let end = start + values.len() * 4;
        debug_assert!(
            end <= self.bytes.len(),
            "ShaderUniforms: write out of range ({end} > {})",
            self.bytes.len(),
        );
        for (i, v) in values.iter().enumerate() {
            self.bytes[start + i * 4..start + (i + 1) * 4].copy_from_slice(&v.to_ne_bytes());
        }
    }

    fn read_float(&self, offset: u32) -> f32 {
        let start = offset as usize;
        let mut buf = [0u8; 4];
        buf.copy_from_slice(&self.bytes[start..start + 4]);
        f32::from_ne_bytes(buf)
    }
}

#[inline]
const fn kind_matches(actual: UniformKind, expected: UniformKind) -> bool {
    // Discriminant-only match; we don't care about Pad's payload.
    matches!(
        (actual, expected),
        (UniformKind::Float, UniformKind::Float)
            | (UniformKind::Vec2, UniformKind::Vec2)
            | (UniformKind::Vec4, UniformKind::Vec4)
            | (UniformKind::Mat3, UniformKind::Mat3)
            | (UniformKind::Pad(_), UniformKind::Pad(_))
    )
}

impl PartialEq for ShaderUniforms {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.layout, &other.layout) && self.bytes == other.bytes
    }
}

impl Eq for ShaderUniforms {}

impl Hash for ShaderUniforms {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.layout) as usize).hash(state);
        self.bytes.hash(state);
    }
}

impl fmt::Debug for ShaderUniforms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Avoid dumping the byte blob — print a one-line summary
        // suitable for logs and `Primitive::Shader`'s Debug impl.
        f.debug_struct("ShaderUniforms")
            .field("layout_fields", &self.layout.fields().len())
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paint_schema_one_float() -> ShaderSchema {
        ShaderSchema::paint().with_uniform("time", UniformKind::Float)
    }

    #[test]
    fn align_up_powers_of_two() {
        assert_eq!(align_up(0, 4), 0);
        assert_eq!(align_up(1, 4), 4);
        assert_eq!(align_up(4, 4), 4);
        assert_eq!(align_up(5, 8), 8);
        assert_eq!(align_up(7, 16), 16);
        assert_eq!(align_up(17, 16), 32);
        assert_eq!(align_up(48, 16), 48);
    }

    #[test]
    fn layout_single_float_pads_to_16() {
        let layout = ShaderLayout::from_schema(&paint_schema_one_float());
        assert_eq!(layout.fields().len(), 1);
        assert_eq!(layout.fields()[0].offset, 0);
        assert_eq!(layout.fields()[0].kind, UniformKind::Float);
        assert_eq!(layout.total_size(), 16, "block padded up to 16 for UBO");
    }

    #[test]
    fn layout_packs_float_then_vec2_tight() {
        // Float at 0..4, Vec2 must align to 8 → starts at 8.
        // Implicit 4-byte gap between them would panic; with an
        // explicit Pad(4) we accept it.
        let schema = ShaderSchema::paint()
            .with_uniform("a", UniformKind::Float)
            .with_uniform("_pad0", UniformKind::Pad(4))
            .with_uniform("b", UniformKind::Vec2);
        let layout = ShaderLayout::from_schema(&schema);
        assert_eq!(layout.fields()[0].offset, 0);
        assert_eq!(layout.fields()[1].offset, 4); // Pad
        assert_eq!(layout.fields()[2].offset, 8); // Vec2
        assert_eq!(layout.total_size(), 16);
    }

    #[test]
    fn layout_panics_on_implicit_vec4_after_float() {
        let schema = ShaderSchema::paint()
            .with_uniform("scalar", UniformKind::Float)
            .with_uniform("color", UniformKind::Vec4);
        let result = std::panic::catch_unwind(|| ShaderLayout::from_schema(&schema));
        let err = result.expect_err("schema should reject implicit gap");
        let msg = err
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| err.downcast_ref::<&'static str>().copied())
            .unwrap_or("");
        assert!(msg.contains("UniformKind::Pad(12)"), "msg was: {msg}");
        assert!(msg.contains("color"), "msg was: {msg}");
    }

    #[test]
    fn layout_accepts_explicit_pad_before_vec4() {
        let schema = ShaderSchema::paint()
            .with_uniform("scalar", UniformKind::Float)
            .with_uniform("_pad", UniformKind::Pad(12))
            .with_uniform("color", UniformKind::Vec4);
        let layout = ShaderLayout::from_schema(&schema);
        assert_eq!(layout.fields()[2].offset, 16);
        assert_eq!(layout.total_size(), 32);
    }

    #[test]
    fn layout_mat3_is_48_bytes_at_16_align() {
        let schema = ShaderSchema::paint().with_uniform("m", UniformKind::Mat3);
        let layout = ShaderLayout::from_schema(&schema);
        assert_eq!(layout.fields()[0].offset, 0);
        assert_eq!(layout.total_size(), 48);
    }

    #[test]
    fn layout_vec4_first_packs_neighbors_tight() {
        let schema = ShaderSchema::paint()
            .with_uniform("color", UniformKind::Vec4)
            .with_uniform("scalar", UniformKind::Float);
        let layout = ShaderLayout::from_schema(&schema);
        assert_eq!(layout.fields()[0].offset, 0);
        assert_eq!(layout.fields()[1].offset, 16);
        assert_eq!(layout.total_size(), 32, "padded to next 16");
    }

    #[test]
    fn emitted_wgsl_round_trips_field_names() {
        let schema = ShaderSchema::paint()
            .with_uniform("time", UniformKind::Float)
            .with_uniform("_pad", UniformKind::Pad(12))
            .with_uniform("tint", UniformKind::Vec4);
        let layout = ShaderLayout::from_schema(&schema);
        let wgsl = emit_user_uniforms_wgsl(&layout);
        assert!(wgsl.contains("struct UserUniforms {"));
        assert!(wgsl.contains("time: f32"));
        assert!(wgsl.contains("tint: vec4<f32>"));
        // Padding emits a typed filler — no user-visible field name.
        assert!(wgsl.contains("_pad_0: array<u32, 3>"));
        assert!(wgsl.ends_with("};\n"));
    }

    #[test]
    fn registry_assigns_sequential_ids() {
        let mut reg = ShaderRegistry::new();
        let a = reg.register("a", ShaderSource::Wgsl(""), paint_schema_one_float());
        let b = reg.register("b", ShaderSource::Wgsl(""), paint_schema_one_float());
        assert_eq!(a.raw(), 0);
        assert_eq!(b.raw(), 1);
        assert_eq!(reg.len(), 2);
        assert_eq!(reg.lookup(a).name, "a");
        assert_eq!(reg.lookup(b).name, "b");
    }

    #[test]
    // Sequential assertions on a single generated WGSL string; splitting
    // would obscure the source-snippet flow being verified.
    #[allow(clippy::too_many_lines)]
    fn registered_shader_emits_combined_source() {
        let mut reg = ShaderRegistry::new();
        let id = reg.register(
            "demo",
            ShaderSource::Wgsl("// user body\n"),
            paint_schema_one_float(),
        );
        let full = reg.lookup(id).full_wgsl_source();
        // Engine preamble is prepended first, then UserUniforms, then the
        // user-provided source.
        assert!(full.contains("struct EngineUniforms"));
        assert!(full.contains("fn vs_paint"));
        assert!(full.contains("struct UserUniforms {"));
        assert!(full.contains("time: f32"));
        assert!(full.ends_with("// user body\n"));
    }

    #[test]
    fn registered_effect_shader_emits_effect_preamble() {
        let mut reg = ShaderRegistry::new();
        let id = reg.register(
            "demo_effect",
            ShaderSource::Wgsl("// user body\n"),
            ShaderSchema::effect(),
        );
        let full = reg.lookup(id).full_wgsl_source();
        assert!(full.contains("fn vs_effect"));
        assert!(full.contains("src_texture"));
        assert!(full.contains("src_sampler"));
    }

    fn registry_with_demo_shader() -> (ShaderRegistry, ShaderId) {
        let mut reg = ShaderRegistry::new();
        let id = reg.register(
            "demo",
            ShaderSource::Wgsl(""),
            // Field order chosen so no implicit padding is needed:
            //   time  Float @0..4
            //   _pad  Pad(4) @4..8        // bumps Vec2 to its 8-align
            //   size  Vec2 @8..16
            //   tint  Vec4 @16..32        // already 16-aligned
            ShaderSchema::paint()
                .with_uniform("time", UniformKind::Float)
                .with_uniform("_pad1", UniformKind::Pad(4))
                .with_uniform("size", UniformKind::Vec2)
                .with_uniform("tint", UniformKind::Vec4),
        );
        (reg, id)
    }

    #[test]
    fn uniforms_zero_initialized() {
        let (reg, id) = registry_with_demo_shader();
        let layout = Arc::clone(&reg.lookup(id).layout);
        let u = ShaderUniforms::new(layout);
        assert_eq!(u.get_float("time"), 0.0);
        assert_eq!(u.get_vec2("size"), [0.0, 0.0]);
        assert_eq!(u.get_vec4("tint"), [0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn uniforms_set_and_get_roundtrip() {
        let (reg, id) = registry_with_demo_shader();
        let layout = Arc::clone(&reg.lookup(id).layout);
        let mut u = ShaderUniforms::new(layout);
        u.set_float("time", 0.25);
        u.set_vec2("size", [800.0, 600.0]);
        u.set_vec4("tint", [1.0, 0.5, 0.25, 1.0]);
        assert!((u.get_float("time") - 0.25).abs() < f32::EPSILON);
        assert_eq!(u.get_vec2("size"), [800.0, 600.0]);
        assert_eq!(u.get_vec4("tint"), [1.0, 0.5, 0.25, 1.0]);
    }

    #[test]
    fn uniforms_set_at_index_matches_set_by_name() {
        let (reg, id) = registry_with_demo_shader();
        let layout = Arc::clone(&reg.lookup(id).layout);
        let mut a = ShaderUniforms::new(Arc::clone(&layout));
        let mut b = ShaderUniforms::new(layout);
        a.set_float("time", 0.5);
        a.set_vec2("size", [10.0, 20.0]);
        // Layout indices: 0=time, 1=_pad1, 2=size, 3=tint.
        b.set_float_at(0, 0.5);
        b.set_vec2_at(2, [10.0, 20.0]);
        assert_eq!(a.bytes(), b.bytes());
    }

    #[test]
    fn uniforms_hash_is_order_independent() {
        // Same final values, different set order → identical bytes,
        // identical hash. Required for primitive-cache stability.
        let (reg, id) = registry_with_demo_shader();
        let layout = Arc::clone(&reg.lookup(id).layout);
        let mut a = ShaderUniforms::new(Arc::clone(&layout));
        let mut b = ShaderUniforms::new(layout);
        a.set_float("time", 0.25);
        a.set_vec4("tint", [1.0, 0.0, 0.0, 1.0]);
        b.set_vec4("tint", [1.0, 0.0, 0.0, 1.0]);
        b.set_float("time", 0.25);
        assert_eq!(a, b);
        let mut ha = std::collections::hash_map::DefaultHasher::new();
        let mut hb = std::collections::hash_map::DefaultHasher::new();
        a.hash(&mut ha);
        b.hash(&mut hb);
        assert_eq!(ha.finish(), hb.finish());
    }

    #[test]
    fn uniforms_with_different_values_differ() {
        let (reg, id) = registry_with_demo_shader();
        let layout = Arc::clone(&reg.lookup(id).layout);
        let mut a = ShaderUniforms::new(Arc::clone(&layout));
        let mut b = ShaderUniforms::new(layout);
        a.set_float("time", 0.0);
        b.set_float("time", 1.0);
        assert_ne!(a, b);
    }

    #[test]
    #[should_panic(expected = "unknown field")]
    fn uniforms_set_unknown_field_panics() {
        let (reg, id) = registry_with_demo_shader();
        let layout = Arc::clone(&reg.lookup(id).layout);
        let mut u = ShaderUniforms::new(layout);
        u.set_float("ghost", 1.0);
    }

    #[test]
    #[should_panic(expected = "Vec2")]
    fn uniforms_set_wrong_kind_panics() {
        let (reg, id) = registry_with_demo_shader();
        let layout = Arc::clone(&reg.lookup(id).layout);
        let mut u = ShaderUniforms::new(layout);
        u.set_vec2("time", [1.0, 2.0]);
    }

    #[test]
    fn uniforms_set_mat3_writes_three_columns_with_zero_w() {
        let schema = ShaderSchema::paint().with_uniform("m", UniformKind::Mat3);
        let mut reg = ShaderRegistry::new();
        let id = reg.register("m_only", ShaderSource::Wgsl(""), schema);
        let layout = Arc::clone(&reg.lookup(id).layout);
        let mut u = ShaderUniforms::new(layout);
        u.set_mat3("m", [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]]);
        // Column 0: bytes 0..16 = (1, 2, 3, 0)
        // Column 1: bytes 16..32 = (4, 5, 6, 0)
        // Column 2: bytes 32..48 = (7, 8, 9, 0)
        let read = |offset: usize| {
            let mut buf = [0u8; 4];
            buf.copy_from_slice(&u.bytes()[offset..offset + 4]);
            f32::from_ne_bytes(buf)
        };
        assert_eq!(read(0), 1.0);
        assert_eq!(read(4), 2.0);
        assert_eq!(read(8), 3.0);
        assert_eq!(read(12), 0.0, "w of col 0 must be zeroed");
        assert_eq!(read(16), 4.0);
        assert_eq!(read(28), 0.0, "w of col 1 must be zeroed");
        assert_eq!(read(32), 7.0);
        assert_eq!(read(44), 0.0, "w of col 2 must be zeroed");
    }

    #[test]
    fn effect_flavor_round_trips() {
        let mut reg = ShaderRegistry::new();
        let id = reg.register(
            "color_matrix",
            ShaderSource::Wgsl(""),
            ShaderSchema::effect().with_uniform("matrix", UniformKind::Mat3),
        );
        assert_eq!(reg.lookup(id).flavor, ShaderFlavor::Effect);
    }

    #[test]
    fn uniforms_bytes_match_total_size() {
        let (reg, id) = registry_with_demo_shader();
        let layout = Arc::clone(&reg.lookup(id).layout);
        let u = ShaderUniforms::new(Arc::clone(&layout));
        assert_eq!(u.bytes().len(), layout.total_size() as usize);
    }

    /// The device's pipeline set builds one pipeline per id, so the ids are
    /// every registered shader's, in registration order.
    #[test]
    fn ids_list_every_registered_shader_in_order() {
        let mut registry = ShaderRegistry::new();
        let first = registry.register(
            "first",
            ShaderSource::Wgsl(
                "@fragment fn fs_paint() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }",
            ),
            ShaderSchema::paint(),
        );
        let second = registry.register(
            "second",
            ShaderSource::Wgsl(
                "@fragment fn fs_paint() -> @location(0) vec4<f32> { return vec4<f32>(0.0); }",
            ),
            ShaderSchema::paint(),
        );
        let ids = registry.ids();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids.collect::<Vec<_>>(), [first, second]);
        assert_eq!(ShaderRegistry::new().ids().len(), 0);
    }
}
