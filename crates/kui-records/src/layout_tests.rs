//! The Rust layouts against the WGSL declarations, through naga.
//!
//! A unit test rather than an integration test so it can name the private
//! reserved fields. naga is a dev-dependency only.

use std::fmt::Write as _;

use bytemuck::Zeroable;
use naga::{Expression, Literal, Module, TypeInner, proc::Layouter};

use crate::flags::*;
use crate::wgsl::RECORDS_WGSL;
use crate::{
    EffectRec, GlyphRec, ImageRec, LineRec, Paint32, PaletteEntry, QuadRec, RowLocal, RowResolved,
    SeriesDrawRec, SpriteRec,
};

/// One Rust struct: its size, alignment, and each field's name, offset and
/// size in declaration order.
struct RustLayout {
    name: &'static str,
    size: usize,
    align: usize,
    members: Vec<(&'static str, usize, usize)>,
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
            border_w,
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
            mode,
            pal,
            params_row,
            reserved,
            row,
            flags
        }),
        rust_layout!(RowLocal {
            parent,
            kind,
            affine,
            opacity,
            clip,
            params,
            curve
        }),
        rust_layout!(RowResolved {
            affine,
            opacity,
            clip,
            clip_box,
            flags,
            reserved
        }),
        rust_layout!(PaletteEntry { rgba }),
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
        let mut align = layout.alignment.round_up(1) as usize;
        // naga's IR keeps the offsets and size an `@align` member gives a
        // struct but not the struct alignment it gives (its layouter takes
        // the members' type alignments). So a struct whose first member
        // carries `@align(N)` has alignment N, as WGSL defines it; its
        // array stride must still equal its size.
        let first_member_align = format!("struct {name} {{\n    @align({}) ", rust.align);
        if align < rust.align && wgsl.contains(&first_member_align) {
            align = rust.align;
            if layout.to_stride() as usize != rust.size {
                found.push(format!(
                    "{name}: array stride {} is not the size",
                    layout.to_stride()
                ));
            }
        }
        if (*span as usize, align) != (rust.size, rust.align) {
            found.push(format!(
                "{name}: WGSL size {span} align {align}, Rust size {} align {}",
                rust.size, rust.align
            ));
        }
        let wgsl_members: Vec<_> = members
            .iter()
            .map(|m| {
                (
                    m.name.as_deref().unwrap_or("<unnamed>"),
                    m.offset as usize,
                    layouter[m.ty].size as usize,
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
        for (wgsl_member, rust_member) in wgsl_members.iter().zip(&rust.members) {
            if wgsl_member != rust_member {
                found.push(format!(
                    "{name}: WGSL member (name, offset, size) {wgsl_member:?}, Rust field {rust_member:?}"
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
        for &(field, offset, size) in &layout.members {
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
fn wgsl_constants_match_rust() {
    let expected: &[(&str, u32)] = &[
        ("FLAG_SNAP", SNAP),
        ("FLAG_PIXEL_FIXED", PIXEL_FIXED),
        ("FLAG_LIT0", LIT0),
        ("FLAG_LIT1", LIT1),
        ("FLAG_OPAQUE", OPAQUE),
        ("QUAD_VARIANT_SHIFT", QUAD_VARIANT_SHIFT),
        ("QUAD_VARIANT_MASK", QUAD_VARIANT_MASK),
        ("LINE_CAP_SHIFT", LINE_CAP_SHIFT),
        ("LINE_CAP_MASK", LINE_CAP_MASK),
        ("LINE_DASH_SHIFT", LINE_DASH_SHIFT),
        ("LINE_DASH_MASK", LINE_DASH_MASK),
        ("SPRITE_RGBA", SPRITE_RGBA),
        ("SPRITE_LINEAR", SPRITE_LINEAR),
        ("PAINT_SLOT_MASK", Paint32::SLOT_MASK),
        ("PAINT_ALPHA_SHIFT", Paint32::ALPHA_SHIFT),
    ];
    let module = parse(RECORDS_WGSL);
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
