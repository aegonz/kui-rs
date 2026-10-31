//! `Harness::scroll_momentum`: a fling's direct phase and its OS tail, as one
//! wheel sequence, both scroll the target the direct phase latched.

use kui::component::{AnyElement, AnyView};
use kui::event::PointerMomentumPhase;
use kui::{LayoutModifiers, ScrollView, ScrollViewElement, TextView, VStack};
use kui_test::Harness;
use kui_test::input::{ScrollPhase, fling_phases};

const ROWS: usize = 400;
const ROW_HEIGHT: f32 = 24.0;

fn rows() -> Harness {
    let mut harness = Harness::builder()
        .legacy_pump()
        .size(400.0, 300.0)
        .build(|| {
            let rows: Vec<Box<dyn AnyView>> = (0..ROWS)
                .map(|row| {
                    Box::new(TextView::new(format!("row {row}")).frame_height(ROW_HEIGHT))
                        as Box<dyn AnyView>
                })
                .collect();
            Box::new(
                ScrollView::vertical(VStack::new(rows))
                    .fill_width()
                    .fill_height(),
            )
        });
    harness.pump_until_idle();
    harness
}

fn find_scroll(element: &dyn AnyElement) -> Option<&ScrollViewElement> {
    if let Some(scroll) = element.as_any().downcast_ref::<ScrollViewElement>() {
        return Some(scroll);
    }
    element
        .children()
        .iter()
        .find_map(|child| find_scroll(child.as_element()))
}

fn scroll_y(harness: &mut Harness) -> f32 {
    let root = harness
        .container_mut()
        .reconciler()
        .root()
        .expect("a mounted root");
    find_scroll(root).expect("the ScrollView").scroll_offset().y
}

#[test]
fn a_fling_scrolls_in_its_direct_phase_and_in_its_tail() {
    let mut harness = rows();
    harness.scroll_momentum(&fling_phases(&[(0.0, -10.0); 3], &[]), 200.0, 150.0);
    let after_direct = scroll_y(&mut harness);
    assert!(after_direct > 0.0, "the direct phase did not scroll");
    // No direct samples: the fling still opens and closes its own direct
    // transaction, which latches the target its tail is handed to.
    harness.scroll_momentum(&fling_phases(&[], &[(0.0, -40.0); 10]), 200.0, 150.0);
    let after_tail = scroll_y(&mut harness);
    assert!(
        after_tail >= after_direct + 300.0,
        "the 400 px tail moved the offset {after_direct} -> {after_tail}"
    );
}

#[test]
fn fling_phases_wrap_the_direct_samples_then_the_tail() {
    let phases = fling_phases(&[(0.0, -1.0)], &[(0.0, -2.0), (0.0, -3.0), (0.0, -4.0)]);
    assert_eq!(
        phases,
        vec![
            ScrollPhase::DirectStart,
            ScrollPhase::Direct { dx: 0.0, dy: -1.0 },
            ScrollPhase::DirectEnd,
            ScrollPhase::Momentum {
                phase: PointerMomentumPhase::Start,
                dx: 0.0,
                dy: -2.0
            },
            ScrollPhase::Momentum {
                phase: PointerMomentumPhase::Update,
                dx: 0.0,
                dy: -3.0
            },
            ScrollPhase::Momentum {
                phase: PointerMomentumPhase::End,
                dx: 0.0,
                dy: -4.0
            },
        ]
    );
    let single = fling_phases(&[], &[(0.0, -5.0)]);
    assert_eq!(
        single[2..],
        [
            ScrollPhase::Momentum {
                phase: PointerMomentumPhase::Start,
                dx: 0.0,
                dy: -5.0
            },
            ScrollPhase::Momentum {
                phase: PointerMomentumPhase::End,
                dx: 0.0,
                dy: 0.0
            },
        ],
        "a one-sample tail still ends"
    );
}
