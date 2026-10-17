//! GPU-17 through the renderer: atlas preparation and tessellation shape
//! each of the audit's five inputs without panicking, and a second
//! renderer over the same text system keeps rendering (the audit's
//! "two-window scene keeps rendering": in debug builds a panic under the
//! shared `Mutex<TextSystem>` poisoned it for every window).

#![cfg(feature = "pixels")]

use std::sync::{Arc, Mutex};

use kui::layout::{Point, Size};
use kui::render::{Primitive, ShaderRegistry, TextPrimitive};
use kui::style::{Color, TextStyle};
use kui::text::TextMeasurer;
use kui_test::pixels::PixelRenderer;

const HEBREW: &str = "\u{05E9}\u{05DC}\u{05D5}\u{05DD}";
const ARABIC: &str = "\u{0645}\u{0631}\u{062D}\u{0628}\u{0627}";

fn inputs() -> [String; 5] {
    [
        format!("a\u{2029}{HEBREW}"),
        format!("{HEBREW}\u{2029}a"),
        format!("x\u{0085}{ARABIC}"),
        format!("\u{001C}{HEBREW}"),
        format!("{HEBREW}\u{2029}123"),
    ]
}

fn style() -> TextStyle {
    TextStyle::new().font_size(20.0).color(Color::BLACK)
}

/// Pixels with any coverage: the pixel target clears to transparent.
fn painted_pixels(image: &image::RgbaImage) -> usize {
    image.pixels().filter(|pixel| pixel[3] > 0).count()
}

#[test]
fn every_input_renders_and_a_second_renderer_keeps_rendering() {
    let shared = Arc::new(Mutex::new(kui_test::fonts::text_system()));
    let measurer = TextMeasurer::from_shared(Arc::clone(&shared));
    let registry = ShaderRegistry::new();
    let mut first =
        PixelRenderer::with_shader_registry_and_text_system(&registry, Arc::clone(&shared));
    let mut second =
        PixelRenderer::with_shader_registry_and_text_system(&registry, Arc::clone(&shared));
    let size = Size::new(240.0, 80.0);
    let ok = [Primitive::text("ok", Point::new(4.0, 4.0), style())];

    let before = second.render_to_image(&ok, &[], size, 1.0);
    assert!(
        painted_pixels(&before) > 0,
        "control: the second renderer paints text"
    );

    for input in inputs() {
        // Layout's side, as TextElement measures.
        let laid_out = measurer.measure(&input, &style(), Some(size.width));
        assert!(laid_out.height > 0.0, "{input:?}");

        let unbounded = Primitive::text(input.as_str(), Point::new(4.0, 4.0), style());
        let mut bounded = TextPrimitive::new(input.as_str(), Point::new(4.0, 4.0)).style(style());
        bounded.max_width = Some(200.0);
        let primitives = [unbounded, Primitive::Text(bounded)];
        // Atlas preparation and tessellation, at 1x and at 2x.
        for scale in [1.0, 2.0] {
            let _image = first.render_to_image(&primitives, &[], size, scale);
        }
    }

    assert!(
        !shared.is_poisoned(),
        "a shaping panic poisoned the shared text system"
    );
    let after = second.render_to_image(&ok, &[], size, 1.0);
    assert_eq!(
        painted_pixels(&after),
        painted_pixels(&before),
        "the second renderer must keep rendering"
    );
}
