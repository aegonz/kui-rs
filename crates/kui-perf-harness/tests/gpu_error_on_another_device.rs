//! A GPU error on another device leaves the harness's renderer replaying
//! what it retained.
//!
//! A device that finds one command of a frame's encoder invalid runs none of
//! them, the copies that fill a population's blocks among them, and reports
//! it to its error handler. The renderer cannot ask whether an encoder ran.
//! It reads the count of uncaptured errors on its own device, and a count
//! that moved since its last frame makes it drop every boundary's retained
//! geometry and raster snapshot.
//!
//! An error on another device says nothing about this renderer's encoders.
//! This test makes another `kui::graphics::GraphicsContext`'s device report
//! one while the harness's renderer has a boundary retained, and holds that
//! the renderer's next frames still replay it. The renderer's own tests
//! reject the encoder of one of its frames and compare the pixels
//! (`renderer_with_error_counter` in kui's unified renderer tests).

use kui::component::layout::HStack;
use kui::component::primitives::RectView;
use kui::component::{View, VisualModifiers};
use kui::style::Color;

/// The vertices a frame tessellates for one square.
const SQUARE: u64 = 4;
/// What a frame tessellates when it draws the whole row from its own
/// buffers: the two squares outside the boundary and the two inside it.
const WHOLE_ROW: u64 = 4 * SQUARE;
/// What a frame tessellates when it draws the boundary from what was
/// retained: the two squares outside it.
const OUTSIDE: u64 = 2 * SQUARE;

/// A row of a 40x40 red square and a 40x40 blue one, 60 px apart.
fn red_and_blue_row() -> impl View {
    HStack::new((
        RectView::filled(Color::RED).size(40.0, 40.0),
        RectView::filled(Color::BLUE).size(40.0, 40.0),
    ))
    .spacing(60.0)
}

/// Make another device report an error to the handler `GraphicsContext`
/// installs on it: an encoder with a render pass that has no attachment,
/// which the device rejects when the encoder is finished and submitted.
/// Returns how many errors that device reported.
fn report_a_gpu_error() -> u64 {
    let gpu = pollster::block_on(kui::graphics::GraphicsContext::new(
        Vec::new(),
        None,
        std::sync::Arc::new(kui::render::ShaderRegistry::new()),
    ));
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    drop(encoder.begin_render_pass(&Default::default()));
    gpu.queue.submit(std::iter::once(encoder.finish()));
    gpu.gpu_errors.get()
}

/// Render frames until one draws the boundary from what was retained, and
/// return how many drew the whole row before it.
///
/// A population waits for a frame with room in its render budget, which the
/// renderer measures on the wall clock here: the frame that retains the
/// boundary is the first one as a rule, and a later one when the test's
/// thread was held up.
fn frames_until_one_replays(frame: &mut impl FnMut(&str) -> u64, when: &str) -> usize {
    for uncached in 0..10 {
        match frame(when) {
            WHOLE_ROW => {}
            OUTSIDE => return uncached,
            vertices => panic!("{when}: a frame tessellated {vertices} vertices"),
        }
    }
    panic!("{when}: ten frames, and none drew the boundary from what was retained");
}

#[test]
fn a_gpu_error_on_another_device_leaves_the_harness_replaying() {
    const WINDOW: (f32, f32) = (300.0, 100.0);

    let mut bare = kui_test::Harness::builder()
        .legacy_pump()
        .size(WINDOW.0, WINDOW.1)
        .build(|| {
            Box::new(HStack::new((
                RectView::filled(Color::BLUE).size(20.0, 40.0),
                red_and_blue_row(),
                RectView::filled(Color::RED).size(20.0, 40.0),
            )))
        });
    bare.pump_until_idle();
    let want = bare.render_to_image();

    let mut bounded = kui_test::Harness::builder()
        .legacy_pump()
        .size(WINDOW.0, WINDOW.1)
        .build(|| {
            Box::new(HStack::new((
                RectView::filled(Color::BLUE).size(20.0, 40.0),
                red_and_blue_row().repaint_boundary(),
                RectView::filled(Color::RED).size(20.0, 40.0),
            )))
        });
    bounded.pump_until_idle();
    // One frame: what it tessellated, which says how it drew the boundary.
    // Every frame shows the row as it is drawn with no boundary.
    let mut frame = |when: &str| {
        let before = kui::metrics::collect_metrics().render_vertex_count;
        let image = bounded.render_to_image();
        let tessellated = kui::metrics::collect_metrics().render_vertex_count - before;
        assert!(
            image.as_raw() == want.as_raw(),
            "{when}: the frame differs from the row with no boundary"
        );
        tessellated
    };

    assert!(
        frames_until_one_replays(&mut frame, "at first") >= 1,
        "the first frame draws the whole row: nothing is retained yet"
    );
    // Retained from here on: replayed as geometry, and composited from the
    // boundary's raster snapshot after the third replay.
    for replay in 1..6 {
        assert_eq!(frame("retained"), OUTSIDE, "replay {replay}");
    }

    assert!(
        report_a_gpu_error() > 0,
        "the other device reported the encoder it rejected"
    );

    for replay in 1..4 {
        assert_eq!(
            frame("after another device's error"),
            OUTSIDE,
            "replay {replay}: another device's error does not move the count \
             the harness's renderer reads, so it still replays what it retained"
        );
    }
}
