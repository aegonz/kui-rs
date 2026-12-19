//! The Rust layouts and binding numbers against the WGSL declarations,
//! through naga.
//!
//! A unit test rather than an integration test so it can name the private
//! fields. naga is a dev-dependency only.

use std::fmt::Write as _;

use bytemuck::Zeroable;
use naga::{ArraySize, Expression, Literal, Module, ScalarKind, TypeInner, proc::Layouter};

use crate::bindings;
use crate::flags::*;
use crate::wgsl::{COMPOSITE_WGSL, EMITTER_PRELUDE_WGSL, PRELUDE_WGSL, RECORDS_WGSL};
use crate::{
    DashEntry, EffectRec, EmitterGlobals, EmitterRec, FrameGlobals, GlyphRec, ImageRec, LineRec,
    Paint32, PaletteEntry, QuadRec, RowResolved, SeriesDrawRec, SlotEntry, SlotFormat, SlotRef,
    SpriteRec,
};

/// The scalar kind of a member, as WGSL declares it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    F32,
    U32,
}

/// A member's WGSL type: a scalar, a vector, a matrix (columns, rows) or a
/// fixed array of scalars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Scalar(Kind),
    Vector(u32, Kind),
    Matrix(u32, u32, Kind),
    Array(u32, Kind),
}

/// The WGSL type each Rust field type must be declared as.
trait GpuShape {
    const SHAPE: Shape;
}

macro_rules! gpu_shape {
    ($($ty:ty => $shape:expr),* $(,)?) => {
        $(impl GpuShape for $ty { const SHAPE: Shape = $shape; })*
    };
}

gpu_shape! {
    f32 => Shape::Scalar(Kind::F32),
    u32 => Shape::Scalar(Kind::U32),
    Paint32 => Shape::Scalar(Kind::U32),
    SlotRef => Shape::Scalar(Kind::U32),
    [f32; 2] => Shape::Vector(2, Kind::F32),
    [f32; 4] => Shape::Vector(4, Kind::F32),
    [u32; 2] => Shape::Vector(2, Kind::U32),
    // Four u16 palette slots, packed two per word.
    [u16; 4] => Shape::Vector(2, Kind::U32),
    [[f32; 2]; 3] => Shape::Matrix(3, 2, Kind::F32),
    [u32; 3] => Shape::Array(3, Kind::U32),
}

fn shape_of<T: GpuShape>(_: &T) -> Shape {
    T::SHAPE
}

/// One member: name, offset, size and type.
type Member = (&'static str, usize, usize, Shape);

/// One Rust struct: its size, alignment, and each field in declaration
/// order.
struct RustLayout {
    name: &'static str,
    size: usize,
    align: usize,
    members: Vec<Member>,
}

macro_rules! rust_layout {
    ($ty:ident { $($field:ident),* $(,)? }) => {{
        let value = $ty::zeroed();
        RustLayout {
            name: stringify!($ty),
            size: size_of::<$ty>(),
            align: align_of::<$ty>(),
            members: vec![$((
                stringify!($field),
                std::mem::offset_of!($ty, $field),
                size_of_val(&value.$field),
                shape_of(&value.$field),
            )),*],
        }
    }};
}

fn rust_layouts() -> Vec<RustLayout> {
    vec![
        rust_layout!(QuadRec {
            rect,
            radii,
            fill,
            border,
            border_bits,
            aux,
            row,
            flags
        }),
        rust_layout!(LineRec {
            ab,
            width,
            color,
            row,
            flags
        }),
        rust_layout!(GlyphRec {
            origin,
            slot,
            color,
            reserved,
            row,
            flags
        }),
        rust_layout!(SpriteRec {
            rect,
            slot,
            tint,
            row,
            flags
        }),
        rust_layout!(ImageRec {
            rect,
            uv,
            slot,
            tint,
            row,
            flags
        }),
        rust_layout!(EffectRec {
            rect,
            params,
            kind,
            row,
            flags
        }),
        rust_layout!(SeriesDrawRec {
            range,
            chunk,
            paint,
            paint2,
            width,
            baseline,
            lower,
            grad_from,
            grad_to,
            stroke,
            row,
            flags
        }),
        rust_layout!(EmitterRec {
            anchor,
            start_ns,
            p0,
            p1,
            seed,
            timing,
            row,
            flags
        }),
        rust_layout!(EmitterGlobals { planned_ns, pad }),
        rust_layout!(RowResolved {
            affine,
            opacity,
            clip,
            clip_box,
            flags,
            reserved
        }),
        rust_layout!(PaletteEntry { rgba }),
        rust_layout!(DashEntry { intervals }),
        rust_layout!(SlotEntry {
            location,
            size,
            aux,
            info
        }),
        rust_layout!(FrameGlobals {
            viewport,
            scale,
            reserved,
            clear
        }),
    ]
}

/// The WGSL under test plus one read-only storage array of each struct, so
/// the validator checks each against the storage address space's rules.
fn module_source(wgsl: &str, layouts: &[RustLayout]) -> String {
    let mut source = wgsl.to_owned();
    for (binding, layout) in layouts.iter().enumerate() {
        writeln!(
            source,
            "@group(0) @binding({binding}) var<storage, read> check_{binding}: array<{}>;",
            layout.name
        )
        .expect("writing to a String cannot fail");
    }
    source
}

fn parse(source: &str) -> Module {
    let module = naga::front::wgsl::parse_str(source).unwrap_or_else(|error| {
        panic!("the WGSL does not parse:\n{}", error.emit_to_string(source))
    });
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap_or_else(|error| panic!("the WGSL does not validate: {error:?}"));
    module
}

fn kind(scalar: naga::Scalar) -> Option<Kind> {
    match (scalar.kind, scalar.width) {
        (ScalarKind::Float, 4) => Some(Kind::F32),
        (ScalarKind::Uint, 4) => Some(Kind::U32),
        _ => None,
    }
}

/// The member's WGSL type, or `None` for a type no Rust field maps to.
fn naga_shape(module: &Module, ty: naga::Handle<naga::Type>) -> Option<Shape> {
    Some(match module.types[ty].inner {
        TypeInner::Scalar(scalar) => Shape::Scalar(kind(scalar)?),
        TypeInner::Vector { size, scalar } => Shape::Vector(size as u32, kind(scalar)?),
        TypeInner::Matrix {
            columns,
            rows,
            scalar,
        } => Shape::Matrix(columns as u32, rows as u32, kind(scalar)?),
        TypeInner::Array {
            base,
            size: ArraySize::Constant(n),
            ..
        } => {
            let TypeInner::Scalar(scalar) = module.types[base].inner else {
                return None;
            };
            Shape::Array(n.get(), kind(scalar)?)
        }
        _ => return None,
    })
}

/// Every difference between the WGSL structs and the Rust layouts.
fn mismatches(wgsl: &str) -> Vec<String> {
    let layouts = rust_layouts();
    let module = parse(&module_source(wgsl, &layouts));
    let mut layouter = Layouter::default();
    layouter
        .update(module.to_ctx())
        .expect("naga lays the types out");
    let mut found = Vec::new();
    let mut wgsl_structs = 0;
    for (handle, ty) in module.types.iter() {
        let TypeInner::Struct { members, span } = &ty.inner else {
            continue;
        };
        wgsl_structs += 1;
        let name = ty.name.as_deref().unwrap_or("<unnamed>");
        let Some(rust) = layouts.iter().find(|layout| layout.name == name) else {
            found.push(format!(
                "{name}: declared in WGSL, not checked against Rust"
            ));
            continue;
        };
        let layout = layouter[handle];
        // naga takes a struct's alignment from its members' types and does
        // not keep the alignment an `@align` member gives it, so the glyph
        // and series-draw structs read 8 here. What the GPU indexes by is
        // the array stride, which must equal the Rust size; the Rust
        // alignment (16, pinned by const asserts) must be a multiple of
        // naga's.
        let naga_align = layout.alignment.round_up(1) as usize;
        if *span as usize != rust.size || layout.to_stride() as usize != rust.size {
            found.push(format!(
                "{name}: WGSL size {span} stride {}, Rust size {}",
                layout.to_stride(),
                rust.size
            ));
        }
        if rust.align % naga_align != 0 {
            found.push(format!(
                "{name}: WGSL align {naga_align}, Rust align {}",
                rust.align
            ));
        }
        let wgsl_members: Vec<_> = members
            .iter()
            .map(|m| {
                (
                    m.name.as_deref().unwrap_or("<unnamed>"),
                    m.offset as usize,
                    layouter[m.ty].size as usize,
                    naga_shape(&module, m.ty),
                )
            })
            .collect();
        if wgsl_members.len() != rust.members.len() {
            found.push(format!(
                "{name}: {} WGSL members, {} Rust fields",
                wgsl_members.len(),
                rust.members.len()
            ));
        }
        for (wgsl_member, &(field, offset, size, shape)) in wgsl_members.iter().zip(&rust.members) {
            if *wgsl_member != (field, offset, size, Some(shape)) {
                found.push(format!(
                    "{name}: WGSL member (name, offset, size, type) {wgsl_member:?}, \
                     Rust field {:?}",
                    (field, offset, size, shape)
                ));
            }
        }
    }
    if wgsl_structs != layouts.len() {
        found.push(format!(
            "{wgsl_structs} WGSL structs, {} Rust layouts",
            layouts.len()
        ));
    }
    found
}

#[test]
fn records_match_wgsl() {
    let found = mismatches(RECORDS_WGSL);
    assert!(
        found.is_empty(),
        "WGSL and Rust layouts differ:\n{}",
        found.join("\n")
    );
}

#[test]
fn rust_fields_tile_each_struct_with_no_gap() {
    // With every field listed and no padding, the next field starts where
    // the last one ended and the last ends at the size: a field left out
    // of a list above would show here.
    for layout in rust_layouts() {
        let mut end = 0;
        for &(field, offset, size, _) in &layout.members {
            assert_eq!(
                offset, end,
                "{}.{field} does not start where the field before ends",
                layout.name
            );
            end = offset + size;
        }
        assert_eq!(
            end, layout.size,
            "{} has bytes no field covers",
            layout.name
        );
    }
}

#[test]
fn layout_check_catches_a_swapped_member() {
    let swapped = RECORDS_WGSL.replacen(
        "    fill: u32,\n    border: u32,",
        "    border: u32,\n    fill: u32,",
        1,
    );
    assert_ne!(swapped, RECORDS_WGSL, "the mutant must change the WGSL");
    let found = mismatches(&swapped);
    assert!(
        found
            .iter()
            .any(|line| line.starts_with("QuadRec:") && line.contains("\"border\"")),
        "swapping fill and border in the WGSL went unnoticed: {found:?}"
    );
}

#[test]
fn layout_check_catches_a_changed_member_type() {
    for (from, to) in [
        ("    border_bits: u32,", "    border_bits: f32,"),
        ("    radii: vec2<u32>,", "    radii: vec2<f32>,"),
    ] {
        let changed = RECORDS_WGSL.replacen(from, to, 1);
        assert_ne!(changed, RECORDS_WGSL, "the mutant must change the WGSL");
        let found = mismatches(&changed);
        assert!(
            found.iter().any(|line| line.starts_with("QuadRec:")),
            "`{to}` against the Rust field went unnoticed: {found:?}"
        );
    }
}

#[test]
fn wgsl_constants_match_rust() {
    let expected: &[(&str, u32)] = &[
        ("FLAG_SNAP", SNAP),
        ("FLAG_PIXEL_FIXED", PIXEL_FIXED),
        ("FLAG_LIT0", LIT0),
        ("FLAG_LIT1", LIT1),
        ("FLAG_OPAQUE", OPAQUE),
        ("QUAD_VARIANT_SHIFT", QUAD_VARIANT_SHIFT),
        ("QUAD_VARIANT_MASK", QUAD_VARIANT_MASK),
        ("QUAD_AUX_LITERAL", QUAD_AUX_LITERAL),
        ("QUAD_GRADIENT", QUAD_GRADIENT),
        ("QUAD_INSET_MIRROR", QUAD_INSET_MIRROR),
        ("QUAD_GRADIENT_ANGLE_SHIFT", QUAD_GRADIENT_ANGLE_SHIFT),
        ("QUAD_GRADIENT_ANGLE_MASK", QUAD_GRADIENT_ANGLE_MASK),
        ("LINE_CAP_SHIFT", LINE_CAP_SHIFT),
        ("LINE_CAP_MASK", LINE_CAP_MASK),
        ("LINE_SNAP_ON_SCALE", LINE_SNAP_ON_SCALE),
        ("LINE_BASELINE", LINE_BASELINE),
        ("LINE_DASH_SHIFT", LINE_DASH_SHIFT),
        ("LINE_DASH_MASK", LINE_DASH_MASK),
        ("SPRITE_RGBA", SPRITE_RGBA),
        ("SPRITE_LINEAR", SPRITE_LINEAR),
        ("EMITTER_KIND_SHIFT", EMITTER_KIND_SHIFT),
        ("EMITTER_KIND_MASK", EMITTER_KIND_MASK),
        ("EMITTER_ADD", EMITTER_ADD),
        ("EMITTER_SPARK", EMITTER_SPARK),
        ("EMITTER_FADE_SHIFT", EMITTER_FADE_SHIFT),
        ("EMITTER_FADE_MASK", EMITTER_FADE_MASK),
        ("EMITTER_EASE_SHIFT", EMITTER_EASE_SHIFT),
        ("EMITTER_EASE_MASK", EMITTER_EASE_MASK),
        ("EMITTER_PALETTE_SHIFT", EMITTER_PALETTE_SHIFT),
        ("EMITTER_PALETTE_MASK", EMITTER_PALETTE_MASK),
        ("EMITTER_LOOP", crate::EMITTER_LOOP),
        ("SERIES_MODE_SHIFT", SeriesDrawRec::MODE_SHIFT),
        ("SERIES_MODE_MASK", SeriesDrawRec::MODE_MASK),
        ("SERIES_MODE_LINE", SeriesDrawRec::MODE_LINE),
        ("SERIES_MODE_AREA", SeriesDrawRec::MODE_AREA),
        ("SERIES_MODE_BAND", SeriesDrawRec::MODE_BAND),
        ("SERIES_GRADIENT", SeriesDrawRec::GRADIENT),
        ("SERIES_AREA_LINE", SeriesDrawRec::AREA_LINE),
        ("SERIES_STROKE_LITERAL", SeriesDrawRec::STROKE_LITERAL),
        ("SERIES_DASH_SHIFT", SeriesDrawRec::DASH_SHIFT),
        ("SERIES_DASH_MASK", SeriesDrawRec::DASH_MASK),
        ("SERIES_NO_RANGE", SeriesDrawRec::NO_RANGE),
        ("SERIES_PIPELINE_GENERAL", SeriesDrawRec::PIPELINE_GENERAL),
        ("SERIES_PIPELINE_LINE", SeriesDrawRec::PIPELINE_LINE),
        ("SERIES_PIPELINE_AREA", SeriesDrawRec::PIPELINE_AREA),
        ("SERIES_COLUMN_SEGMENTS", SeriesDrawRec::COLUMN_SEGMENTS),
        ("PAINT_SLOT_MASK", Paint32::SLOT_MASK),
        ("PAINT_ALPHA_SHIFT", Paint32::ALPHA_SHIFT),
        ("SLOT_REF_INDEX_MASK", SlotRef::MAX_INDEX),
        ("SLOT_REF_GENERATION_SHIFT", SlotRef::GENERATION_SHIFT),
        ("SLOT_ENTRY_GENERATION_MASK", SlotEntry::GENERATION_MASK),
        ("SLOT_ENTRY_FORMAT_SHIFT", SlotEntry::FORMAT_SHIFT),
        ("SLOT_ENTRY_FORMAT_MASK", SlotEntry::FORMAT_MASK),
        ("SLOT_ENTRY_FORMAT_COVERAGE", SlotFormat::Coverage as u32),
        ("SLOT_ENTRY_FORMAT_RGBA8", SlotFormat::Rgba8 as u32),
        ("KUI_GROUP", bindings::GROUP),
        ("KUI_SLOTTED_GROUP", bindings::SLOTTED_GROUP),
        ("KUI_SERIES_GROUP", bindings::SERIES_GROUP),
        ("BINDING_GLOBALS", bindings::GLOBALS),
        ("BINDING_ROWS", bindings::ROWS),
        ("BINDING_PALETTE", bindings::PALETTE),
        ("BINDING_QUADS", bindings::QUADS),
        ("BINDING_LINES", bindings::LINES),
        ("BINDING_DASHES", bindings::DASHES),
        ("BINDING_GLYPHS", bindings::GLYPHS),
        ("BINDING_SPRITES", bindings::SPRITES),
        ("BINDING_SLOTS", bindings::SLOTS),
        ("BINDING_SERIES_DRAWS", bindings::SERIES_DRAWS),
        ("BINDING_SERIES_BARS", bindings::SERIES_BARS),
        ("BINDING_SERIES_POINTS", bindings::SERIES_POINTS),
        ("BINDING_SERIES_HEADERS", bindings::SERIES_HEADERS),
        ("BINDING_EFFECT_PARAMS", bindings::EFFECT_PARAMS),
        ("BINDING_CLIPS", bindings::CLIPS),
        ("BINDING_ORDER", bindings::ORDER),
        ("BINDING_IMAGES", bindings::IMAGES),
        ("BINDING_SHADOWS", bindings::SHADOWS),
        ("BINDING_GLYPH_HEAP", bindings::GLYPH_HEAP),
        ("BINDING_FIRST_TEXTURE", bindings::FIRST_TEXTURE),
    ];
    let module = parse(PRELUDE_WGSL);
    let mut seen = 0;
    for (_, constant) in module.constants.iter() {
        let name = constant.name.as_deref().unwrap_or("<unnamed>");
        let Expression::Literal(Literal::U32(value)) = module.global_expressions[constant.init]
        else {
            panic!("WGSL constant {name} is not a u32 literal");
        };
        let rust = expected.iter().find(|(n, _)| *n == name).map(|&(_, v)| v);
        assert_eq!(rust, Some(value), "WGSL constant {name} = {value:#x}");
        seen += 1;
    }
    assert_eq!(seen, expected.len(), "every Rust constant has a WGSL twin");
}

#[test]
fn bindings_match_rust() {
    let (main, slotted, series) = (
        bindings::GROUP,
        bindings::SLOTTED_GROUP,
        bindings::SERIES_GROUP,
    );
    let expected: &[(&str, u32, u32, &str)] = &[
        ("kui_rows", main, bindings::ROWS, "RowResolved"),
        ("kui_palette", main, bindings::PALETTE, "PaletteEntry"),
        ("kui_quads", main, bindings::QUADS, "QuadRec"),
        ("kui_lines", main, bindings::LINES, "LineRec"),
        ("kui_dashes", main, bindings::DASHES, "DashEntry"),
        ("kui_glyphs", slotted, bindings::GLYPHS, "GlyphRec"),
        ("kui_sprites", slotted, bindings::SPRITES, "SpriteRec"),
        ("kui_slots", slotted, bindings::SLOTS, "SlotEntry"),
        (
            "kui_series_draws",
            series,
            bindings::SERIES_DRAWS,
            "SeriesDrawRec",
        ),
        (
            "kui_series_points",
            series,
            bindings::SERIES_POINTS,
            "vec2<f32>",
        ),
        (
            "kui_series_headers",
            series,
            bindings::SERIES_HEADERS,
            "vec4<u32>",
        ),
        ("kui_order", main, bindings::ORDER, "u32"),
        ("kui_images", main, bindings::IMAGES, "ImageRec"),
        ("kui_glyph_heap", slotted, bindings::GLYPH_HEAP, "u32"),
    ];
    assert_ne!(main, slotted);
    assert_ne!(main, series);
    assert_ne!(slotted, series);
    let uniforms = 1;
    let module = parse(PRELUDE_WGSL);
    let mut seen = 0;
    for (_, global) in module.global_variables.iter() {
        let name = global.name.as_deref().unwrap_or("<unnamed>");
        let binding = global.binding.as_ref().expect("every global is bound");
        if name == "kui_globals" {
            // The one uniform: the frame globals, whole, at binding 0.
            assert_eq!(global.space, naga::AddressSpace::Uniform);
            assert_eq!(
                (binding.group, binding.binding),
                (bindings::GROUP, bindings::GLOBALS)
            );
            assert_eq!(
                module.types[global.ty].name.as_deref(),
                Some("FrameGlobals")
            );
            seen += 1;
            continue;
        }
        assert_eq!(
            global.space,
            naga::AddressSpace::Storage {
                access: naga::StorageAccess::LOAD
            }
        );
        let TypeInner::Array { base, .. } = module.types[global.ty].inner else {
            panic!("{name} is not an array");
        };
        let element = match &module.types[base] {
            naga::Type {
                name: Some(name), ..
            } => name.clone(),
            naga::Type {
                inner: TypeInner::Scalar(s),
                ..
            } if kind(*s) == Some(Kind::U32) => "u32".to_owned(),
            naga::Type {
                inner: TypeInner::Vector { size, scalar },
                ..
            } => match (*size as u32, kind(*scalar)) {
                (2, Some(Kind::F32)) => "vec2<f32>".to_owned(),
                (4, Some(Kind::U32)) => "vec4<u32>".to_owned(),
                _ => panic!("{name}: element type {size:?} {scalar:?}"),
            },
            other => panic!("{name}: element type {other:?}"),
        };
        let rust = expected.iter().find(|(n, ..)| *n == name);
        assert_eq!(
            rust.map(|&(_, g, b, e)| (g, b, e)),
            Some((binding.group, binding.binding, element.as_str())),
            "WGSL binding {name}"
        );
        seen += 1;
    }
    assert_eq!(
        seen,
        expected.len() + uniforms,
        "every declared binding is checked"
    );
}

#[test]
fn binding_numbers_are_unique_and_contiguous() {
    // No two bindings share a number, the reserved ones included.
    let mut numbers = [
        bindings::GLOBALS,
        bindings::ROWS,
        bindings::PALETTE,
        bindings::QUADS,
        bindings::LINES,
        bindings::DASHES,
        bindings::GLYPHS,
        bindings::SPRITES,
        bindings::SLOTS,
        bindings::SERIES_DRAWS,
        bindings::SERIES_BARS,
        bindings::SERIES_POINTS,
        bindings::SERIES_HEADERS,
        bindings::EFFECT_PARAMS,
        bindings::CLIPS,
        bindings::ORDER,
        bindings::IMAGES,
        bindings::SHADOWS,
        bindings::GLYPH_HEAP,
    ];
    numbers.sort_unstable();
    assert_eq!(numbers.to_vec(), (0..=18).collect::<Vec<_>>());
    assert_eq!(bindings::FIRST_TEXTURE, 19, "textures follow the buffers");
}

#[test]
fn composite_bindings_match_rust() {
    use bindings::composite;
    let module = parse(COMPOSITE_WGSL);
    let constants: Vec<(String, u32)> = module
        .constants
        .iter()
        .map(|(_, constant)| {
            let Expression::Literal(Literal::U32(value)) = module.global_expressions[constant.init]
            else {
                panic!("WGSL constant {:?} is not a u32 literal", constant.name);
            };
            (constant.name.clone().unwrap_or_default(), value)
        })
        .collect();
    assert_eq!(
        constants,
        [
            ("KUI_COMPOSITE_GROUP".to_owned(), composite::GROUP),
            ("BINDING_COMPOSITE_SOURCE".to_owned(), composite::SOURCE),
        ]
    );
    let mut seen = Vec::new();
    for (_, global) in module.global_variables.iter() {
        let name = global.name.as_deref().unwrap_or("<unnamed>");
        let binding = global.binding.as_ref().expect("every global is bound");
        assert_eq!(binding.group, composite::GROUP, "{name}");
        let inner = &module.types[global.ty].inner;
        match name {
            "kui_composite_source" => {
                assert_eq!(binding.binding, composite::SOURCE);
                assert!(
                    matches!(
                        inner,
                        TypeInner::Image {
                            dim: naga::ImageDimension::D2,
                            arrayed: false,
                            class: naga::ImageClass::Sampled {
                                kind: ScalarKind::Float,
                                multi: false
                            },
                        }
                    ),
                    "{name}: {inner:?}"
                );
            }
            other => panic!("an unchecked composite binding {other}"),
        }
        seen.push(name.to_owned());
    }
    assert_eq!(
        seen,
        ["kui_composite_source"],
        "the one binding is declared"
    );
}

#[test]
fn emitter_bindings_match_rust() {
    use bindings::emitter;
    let module = parse(EMITTER_PRELUDE_WGSL);
    let expected_consts: &[(&str, u32)] = &[
        ("KUI_EMITTER_GROUP", emitter::GROUP),
        ("BINDING_EMITTER_GLOBALS", emitter::GLOBALS),
        ("BINDING_EMITTER_ROWS", emitter::ROWS),
        ("BINDING_EMITTER_PALETTE", emitter::PALETTE),
        ("BINDING_EMITTER_RECS", emitter::EMITTERS),
        ("BINDING_EMITTER_TIME", emitter::TIME),
    ];
    for &(name, expected) in expected_consts {
        let found = module.constants.iter().find_map(|(_, c)| {
            (c.name.as_deref() == Some(name)).then(|| {
                let Expression::Literal(Literal::U32(v)) = module.global_expressions[c.init] else {
                    panic!("WGSL constant {name} is not a u32 literal");
                };
                v
            })
        });
        assert_eq!(found, Some(expected), "emitter WGSL constant {name}");
    }
    let expected_globals: &[(&str, u32, bool, &str)] = &[
        ("kui_globals", emitter::GLOBALS, true, "FrameGlobals"),
        ("kui_rows", emitter::ROWS, false, "RowResolved"),
        ("kui_palette", emitter::PALETTE, false, "PaletteEntry"),
        ("kui_emitters", emitter::EMITTERS, false, "EmitterRec"),
        ("kui_emitter_time", emitter::TIME, true, "EmitterGlobals"),
    ];
    let mut seen = 0;
    for (_, global) in module.global_variables.iter() {
        let name = global.name.as_deref().unwrap_or("<unnamed>");
        let binding = global.binding.as_ref().expect("every global is bound");
        assert_eq!(binding.group, emitter::GROUP, "{name}");
        let &(_, expected_binding, is_uniform, expected_ty) = expected_globals
            .iter()
            .find(|(n, ..)| *n == name)
            .unwrap_or_else(|| panic!("unexpected emitter global {name}"));
        assert_eq!(binding.binding, expected_binding, "{name}");
        if is_uniform {
            assert_eq!(global.space, naga::AddressSpace::Uniform, "{name}");
            assert_eq!(
                module.types[global.ty].name.as_deref(),
                Some(expected_ty),
                "{name}"
            );
        } else {
            assert_eq!(
                global.space,
                naga::AddressSpace::Storage {
                    access: naga::StorageAccess::LOAD
                },
                "{name}"
            );
            let TypeInner::Array { base, .. } = module.types[global.ty].inner else {
                panic!("{name} is not an array");
            };
            assert_eq!(
                module.types[base].name.as_deref(),
                Some(expected_ty),
                "{name}"
            );
        }
        seen += 1;
    }
    assert_eq!(
        seen,
        expected_globals.len(),
        "every emitter binding is checked"
    );
}
