//! A `RepaintBoundary` that stands between other content of its frame is
//! retained from where its slice lies in the frame's own buffers, and the
//! frames after that draw it from what was retained.
//!
//! The frames render offscreen through `kui_test::Harness`. What each one
//! tessellated is read off the process-wide render metrics, so this binary
//! holds a single test: no other test's frame adds to them.

use kui::component::layout::HStack;
use kui::component::primitives::RectView;
use kui::component::{View, VisualModifiers};
use kui::style::Color;

/// The vertices a frame tessellates for one square.
const SQUARE: u64 = 4;

/// A row of a 40x40 red square and a 40x40 blue one, 60 px apart.
fn red_and_blue_row() -> impl View {
    HStack::new((
        RectView::filled(Color::RED).size(40.0, 40.0),
        RectView::filled(Color::BLUE).size(40.0, 40.0),
    ))
    .spacing(60.0)
}

/// How many pixels of an RGBA image are red, and how many are blue.
fn red_and_blue_pixels(rgba: &[u8]) -> (usize, usize) {
    let count = |channel: usize| {
        rgba.chunks_exact(4)
            .filter(|pixel| {
                pixel[3] > 200
                    && pixel[channel] > 200
                    && (0..3).all(|other| other == channel || pixel[other] < 50)
            })
            .count()
    };
    (count(0), count(2))
}

/// A boundary between a square before it and one after it, in the vertex
/// buffer the boundary's own squares go to. The frame that retains the
/// boundary's geometry copies it out of that buffer, from where the slice
/// stands in it, and from the next frame on the square after the boundary
/// follows the first one directly.
///
/// Each frame is compared with the same row drawn with no boundary in it,
/// and what it tessellated says how it drew the boundary: all four squares
/// while the slice is drawn from the frame's own buffers, and the two
/// outside the boundary once its own are drawn from what was retained, as
/// geometry at first and from the boundary's raster snapshot after that.
///
/// A population waits for a frame with room in its render budget, which the
/// renderer measures on the wall clock here: the frame that retains the
/// boundary is the first one as a rule, and a later one when the test's
/// thread was held up.
#[test]
fn a_boundary_between_other_content_is_retained_from_its_place_in_the_frame() {
    const WINDOW: (f32, f32) = (300.0, 100.0);
    const FRAMES: usize = 10;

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
    assert_eq!(
        red_and_blue_pixels(want.as_raw()),
        (40 * 40 + 20 * 40, 40 * 40 + 20 * 40)
    );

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
    let mut capture = None;
    let mut tessellated = Vec::with_capacity(FRAMES);
    for frame in 0..FRAMES {
        let (primitives, _, slices) = bounded.render_owned_recording();
        let [slice] = slices.as_slice() else {
            panic!("frame {frame}: one boundary, one slice: {slices:?}");
        };
        assert_eq!(*capture.get_or_insert(slice.capture_id), slice.capture_id);
        assert!(
            0 < slice.start && slice.end < primitives.len(),
            "frame {frame}: the frame draws before the slice and after it: {slice:?} of {}",
            primitives.len()
        );
        let before = kui::metrics::collect_metrics().render_vertex_count;
        let image = bounded.render_to_image();
        tessellated.push(kui::metrics::collect_metrics().render_vertex_count - before);
        assert!(
            image.as_raw() == want.as_raw(),
            "frame {frame}: {:?} red and blue pixels, {:?} with no boundary",
            red_and_blue_pixels(image.as_raw()),
            red_and_blue_pixels(want.as_raw())
        );
    }

    let whole_row = tessellated
        .iter()
        .take_while(|&&vertices| vertices == 4 * SQUARE)
        .count();
    assert!(
        (1..FRAMES).contains(&whole_row),
        "the first frames draw the whole row from their own buffers, until one of them has \
         retained the boundary: {tessellated:?}"
    );
    assert!(
        tessellated[whole_row..]
            .iter()
            .all(|&vertices| vertices == 2 * SQUARE),
        "every frame after that tessellates the two squares outside the boundary, and draws \
         the boundary's own from what was retained: {tessellated:?}"
    );
}
