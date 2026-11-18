//! Pixel goldens for styled text: family, weight, italic, letter spacing,
//! one- and two-line ellipsis and a missing family, at 1x and 2x.
//!
//! The text system holds two distinct families, Tuffy (the default, from
//! `kui_test::fonts`) and IBM Plex Sans (regular, bold and italic faces,
//! SIL Open Font License, vendored in `fonts/` with its license). With one
//! face only, a family that is dropped or resolved wrongly, a weight or a
//! slant renders exactly like the default and a golden cannot see it, so
//! every case here is asserted to differ from every other.
//!
//! Each frame must match its golden exactly (no tolerance): these goldens
//! pin text output through changes to the style types and the shaper's
//! inputs. Refresh after review with
//! `KUI_UPDATE_GOLDEN=1 cargo test -p kui-test --features pixels --test text_style_goldens`.
//!
//! macOS only: the goldens are Metal output.

#![cfg(all(feature = "pixels", target_os = "macos"))]

use std::sync::{Arc, Mutex};

use image::RgbaImage;
use kui::layout::{Point, Rect, Size};
use kui::render::{Primitive, ShaderRegistry, TextPrimitive};
use kui::style::{Color, FontWeight, TextOverflow, TextStyle};
use kui::text::TextSystem;
use kui_test::goldens::{PixelTolerance, assert_pixel_golden};
use kui_test::pixels::PixelRenderer;

const PLEX_REGULAR: &[u8] = include_bytes!("../fonts/IBMPlexSans-Regular.ttf");
const PLEX_BOLD: &[u8] = include_bytes!("../fonts/IBMPlexSans-Bold.ttf");
const PLEX_ITALIC: &[u8] = include_bytes!("../fonts/IBMPlexSans-Italic.ttf");
const PLEX: &str = "IBM Plex Sans";

const SCALES: [f32; 2] = [1.0, 2.0];
const CANVAS: Size = Size {
    width: 240.0,
    height: 64.0,
};
const SAMPLE: &str = "Quiet fox 0123";
/// Wider than [`TRUNCATE_WIDTH`] on one line, and more than two lines when
/// wrapped to it.
const LONG: &str = "The quick brown fox jumps over the lazy dog again and again";
const TRUNCATE_WIDTH: f32 = 150.0;

/// One styled run of text: its golden id, content, style and wrap width.
struct Case {
    id: &'static str,
    text: &'static str,
    style: fn() -> TextStyle,
    max_width: Option<f32>,
}

fn base() -> TextStyle {
    TextStyle::new().font_size(18.0).color(Color::BLACK)
}

fn cases() -> [Case; 8] {
    [
        Case {
            id: "default",
            text: SAMPLE,
            style: base,
            max_width: None,
        },
        Case {
            id: "family",
            text: SAMPLE,
            style: || base().font_family(PLEX),
            max_width: None,
        },
        Case {
            id: "family_bold",
            text: SAMPLE,
            style: || base().font_family(PLEX).weight(FontWeight::Bold),
            max_width: None,
        },
        Case {
            id: "family_italic",
            text: SAMPLE,
            style: || base().font_family(PLEX).italic(),
            max_width: None,
        },
        Case {
            id: "letter_spacing",
            text: SAMPLE,
            style: || base().letter_spacing(3.0),
            max_width: None,
        },
        Case {
            id: "ellipsis_one_line",
            text: LONG,
            style: || base().single_line(),
            max_width: Some(TRUNCATE_WIDTH),
        },
        Case {
            id: "ellipsis_two_lines",
            text: LONG,
            style: || base().max_lines(2).overflow(TextOverflow::Ellipsis),
            max_width: Some(TRUNCATE_WIDTH),
        },
        // Its own text, so its golden differs from `family`'s; the test
        // below checks which face it falls back to.
        Case {
            id: "missing_family",
            text: "Fallback 4567",
            style: || base().font_family("No Such Family"),
            max_width: None,
        },
    ]
}

/// A fresh renderer per frame, so no raster cache carries from one frame to
/// the next.
fn renderer() -> PixelRenderer {
    let fonts = TextSystem::with_bundled_fonts(
        [
            kui_test::fonts::FONT_BYTES,
            PLEX_REGULAR,
            PLEX_BOLD,
            PLEX_ITALIC,
        ],
        kui_test::fonts::FAMILY,
    );
    PixelRenderer::with_shader_registry_and_text_system(
        &ShaderRegistry::new(),
        Arc::new(Mutex::new(fonts)),
    )
}

fn render(text: &str, style: TextStyle, max_width: Option<f32>, scale: f32) -> RgbaImage {
    let mut run = TextPrimitive::new(text, Point::new(4.0, 4.0)).style(style);
    run.max_width = max_width;
    let primitives = [
        Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, CANVAS.width, CANVAS.height),
            Color::WHITE,
        ),
        Primitive::Text(run),
    ];
    renderer().render_to_image(&primitives, &[], CANVAS, scale)
}

fn render_case(case: &Case, scale: f32) -> RgbaImage {
    render(case.text, (case.style)(), case.max_width, scale)
}

fn golden_id(case: &Case, scale: f32) -> String {
    format!("text_style_{}@{}x", case.id, scale.round() as u32)
}

#[test]
fn styled_text_matches_its_goldens_and_no_two_cases_render_alike() {
    for scale in SCALES {
        let frames: Vec<(&'static str, RgbaImage)> = cases()
            .iter()
            .map(|case| {
                let frame = render_case(case, scale);
                assert_pixel_golden(&golden_id(case, scale), &frame, PixelTolerance::EXACT);
                (case.id, frame)
            })
            .collect();
        for (index, (id, frame)) in frames.iter().enumerate() {
            for (other_id, other) in &frames[index + 1..] {
                assert_ne!(
                    frame.as_raw(),
                    other.as_raw(),
                    "`{id}` and `{other_id}` render the same at {scale}x: one of them \
                     checks nothing"
                );
            }
        }
    }
}

#[test]
fn the_ellipsis_cases_really_truncate() {
    for case in cases()
        .iter()
        .filter(|case| case.id.starts_with("ellipsis"))
    {
        for scale in SCALES {
            let clipped = render(
                case.text,
                (case.style)().overflow(TextOverflow::Clip),
                case.max_width,
                scale,
            );
            assert_ne!(
                render_case(case, scale).as_raw(),
                clipped.as_raw(),
                "`{}` at {scale}x renders as the clipped text: nothing was ellipsized",
                case.id
            );
        }
    }
}

#[test]
fn a_missing_family_renders_in_the_fallback_face() {
    // With several bundled faces, cosmic-text's fallback for a family no
    // font has is IBM Plex Sans regular, not the default family the
    // generic families are aliased to. This pins that choice: a change to
    // how a missing family resolves shows here.
    let missing = cases()
        .into_iter()
        .find(|case| case.id == "missing_family")
        .expect("the missing-family case");
    for scale in SCALES {
        let frame = render_case(&missing, scale);
        assert!(
            frame.as_raw() == render(missing.text, base().font_family(PLEX), None, scale).as_raw(),
            "at {scale}x a missing family renders as IBM Plex Sans regular"
        );
        assert!(
            frame.as_raw() != render(missing.text, base(), None, scale).as_raw(),
            "at {scale}x a missing family no longer renders unlike the default family"
        );
    }
}
