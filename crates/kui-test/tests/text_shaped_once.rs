//! One shape per changed string (PERF-23, G11), end to end: layout
//! through the bundled-font measurer, then the window's damage diff over
//! that measurer, then atlas preparation and tessellation through the
//! pixel renderer, all on this test's thread, counted with
//! `TextCounters::this_thread()`.

#![cfg(feature = "pixels")]

use kui::component::AnyView;
use kui::component::layout::VStack;
use kui::component::primitives::TextView;
use kui::damage::PrimitiveDamageTracker;
use kui::layout::Size;
use kui::render::RecordedPrimitives;
use kui::state::Observable;
use kui::style::TextStyle;
use kui::text::{TextCounters, TextMeasurer};
use kui::{Reactive, ReactiveContext};
use kui_test::{Harness, fonts};

const LABELS: u64 = 20;
/// The column height: tall enough that no stack compression pass runs.
const HEIGHT: f32 = 4_000.0;

/// The labels of one scene.
#[derive(Clone, Copy)]
enum Labels {
    /// Short labels that fit a 400 px column.
    Fitting,
    /// Labels that wrap in a 60 px column.
    Wrapping,
    /// Single-line ellipsis labels truncated in a 60 px column.
    Truncated,
}

impl Labels {
    const fn column_width(self) -> f32 {
        match self {
            Self::Fitting => 400.0,
            Self::Wrapping | Self::Truncated => 60.0,
        }
    }
}

fn harness(scale: f32, labels: Labels, tick: &Observable<u64>) -> Harness {
    let tick = tick.clone();
    Harness::builder()
        .legacy_pump()
        .deterministic_font()
        .size(labels.column_width(), HEIGHT)
        .scale_factor(scale)
        .build(move || -> Box<dyn AnyView> {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let tick = ctx.read(&tick);
                let views: Vec<Box<dyn AnyView>> = (0..LABELS)
                    .map(|index| {
                        let view = match labels {
                            Labels::Fitting => TextView::new(format!("{tick:05}-{index:02}")),
                            Labels::Wrapping => {
                                TextView::new(format!("{tick:05} wrapping label {index:02}"))
                            }
                            Labels::Truncated => {
                                TextView::new(format!("{tick:05} truncated label {index:02}"))
                                    .truncate()
                            }
                        };
                        Box::new(view) as Box<dyn AnyView>
                    })
                    .collect();
                VStack::new(views)
            }))
        })
}

/// One frame as a window runs it: rebuild and layout, the compositor's
/// damage diff of the recorded primitives against the previous frame's
/// (which measures each changed label's old and new text), then atlas
/// preparation and tessellation.
fn frame(harness: &mut Harness, damage: &mut PrimitiveDamageTracker, viewport: Size) {
    harness.pump_until_idle();
    let (primitives, ids, slices) = harness.render_owned_recording();
    let _ = damage.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&primitives, &ids, &slices),
        viewport,
    );
    let _image = harness.render_to_image();
}

/// Shape requests per tick: rebuild, layout, damage and render of `LABELS`
/// new strings, three ticks after a warm frame.
fn shapes_per_tick(scale: f32, labels: Labels) -> Vec<u64> {
    let tick = Observable::new(0_u64);
    let warm = TextCounters::this_thread();
    let mut harness = harness(scale, labels, &tick);
    // The compositor's tracker measures through the window's measurer,
    // which shares the renderer's shaped-text cache.
    let measurer = harness
        .environment()
        .get::<TextMeasurer>()
        .cloned()
        .expect("deterministic_font installs a measurer");
    let mut damage = PrimitiveDamageTracker::with_text_measurer(measurer);
    let viewport = Size::new(labels.column_width(), HEIGHT);
    frame(&mut harness, &mut damage, viewport);
    // Guard: the warm frame shaped every label on this thread (layout at
    // least once each). If a later harness steps layout or render on
    // another thread, this names the cause instead of the per-tick counts
    // reading 0.
    let warm_shapes = TextCounters::this_thread().since(warm).shape_invocations;
    assert!(
        warm_shapes >= LABELS,
        "the warm frame shaped {warm_shapes} strings on the test thread, expected at least \
         {LABELS}: does the harness still lay out and render on the calling thread?"
    );
    (1..=3)
        .map(|next| {
            let before = TextCounters::this_thread();
            tick.set(next);
            frame(&mut harness, &mut damage, viewport);
            TextCounters::this_thread().since(before).shape_invocations
        })
        .collect()
}

#[test]
fn a_changed_string_is_shaped_once_at_1x() {
    assert_eq!(shapes_per_tick(1.0, Labels::Fitting), vec![LABELS; 3]);
}

#[test]
fn a_changed_wrapping_string_is_shaped_once_at_1x() {
    assert_eq!(shapes_per_tick(1.0, Labels::Wrapping), vec![LABELS; 3]);
}

#[test]
fn a_changed_truncated_string_is_shaped_once_at_1x() {
    assert_eq!(shapes_per_tick(1.0, Labels::Truncated), vec![LABELS; 3]);
}

#[test]
fn a_changed_string_is_shaped_twice_at_2x_until_logical_shaping() {
    // The render side shapes at physical size, so layout and render each
    // shape every new string once; shaping at logical size makes this
    // `vec![LABELS; 3]`.
    assert_eq!(shapes_per_tick(2.0, Labels::Fitting), vec![2 * LABELS; 3]);
}

#[test]
fn a_font_load_reshapes() {
    let measurer = fonts::text_measurer();
    let style = TextStyle::default();
    let _ = measurer.measure("font load", &style, None);
    let before = TextCounters::this_thread();
    let _ = measurer.measure("font load", &style, None);
    assert_eq!(
        TextCounters::this_thread().since(before).shape_invocations,
        0
    );

    assert!(measurer.load_font(fonts::FONT_BYTES) > 0);
    let before = TextCounters::this_thread();
    let _ = measurer.measure("font load", &style, None);
    assert_eq!(
        TextCounters::this_thread().since(before).shape_invocations,
        1,
        "a font load drops every shaped entry"
    );
}
