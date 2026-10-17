//! A 1 px resize sweep over 200 labels that fit their width (G11,
//! PERF-23).
//!
//! Every step changes each label's width constraint by 1 px. A label that
//! fits lays out the same at every width, so no step should shape
//! anything. Counted with `TextCounters::this_thread()`: layout runs on
//! this test's thread, and other tests' shaping cannot disturb it.

use kui::component::AnyView;
use kui::component::layout::VStack;
use kui::component::primitives::TextView;
use kui::text::TextCounters;
use kui_test::Harness;

const LABELS: usize = 200;
const STEPS: u32 = 100;
const HEIGHT: f32 = 4_000.0;

/// Shape requests made by `STEPS` 1 px widenings, after one warm step.
fn sweep_shapes() -> u64 {
    let mut harness = Harness::builder()
        .deterministic_font()
        .size(400.0, HEIGHT)
        .build(|| -> Box<dyn AnyView> {
            let labels: Vec<Box<dyn AnyView>> = (0..LABELS)
                .map(|index| Box::new(TextView::new(format!("label {index}"))) as Box<dyn AnyView>)
                .collect();
            Box::new(VStack::new(labels))
        });
    harness.pump_until_idle();
    // One step before counting, so mount and first-layout work is not in
    // the reading.
    harness.resize(401.0, HEIGHT);
    harness.pump_until_idle();

    let before = TextCounters::this_thread();
    for step in 2..=STEPS + 1 {
        harness.resize(400.0 + step as f32, HEIGHT);
        harness.pump_until_idle();
    }
    TextCounters::this_thread().since(before).shape_invocations
}

#[test]
fn a_one_px_sweep_over_labels_that_fit() {
    let shapes = sweep_shapes();
    println!("1 px sweep: {shapes} shape requests over {STEPS} steps x {LABELS} labels");
    // A reproduction: every 1 px step lands in a new width bin, so every
    // label reshapes. Once a label that fits is cached independently of
    // its width, this becomes `assert_eq!(shapes, 0)`.
    assert!(shapes > 0, "the sweep reshapes today; got {shapes}");
}
