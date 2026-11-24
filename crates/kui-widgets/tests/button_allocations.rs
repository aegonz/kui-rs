//! A key's hover, press, click and Tab allocate nothing once warm: the
//! dispatch, the frame that repaints the key, and the hover re-test after
//! it, counted by `kui-counters`' allocator for this thread; nor does the
//! frame that rebinds a key to another finish or enables or disables it
//! (the model's new list is made before it). The keys reserve their
//! largest state at mount, so a state or finish change never grows a
//! buffer: no Paint draws past its reserve and no chunk moves.
//!
//! The controls: a planted allocation is counted, and the first frame,
//! which mounts everything, allocates.

mod common;

use common::{Spec, Window, click, down, move_to, tab, up};
use kui_core::phase::{BUILD, PAINT};
use kui_counters::alloc::{Counting, Snapshot};
use kui_widgets::{Feel, Finish, Palette, Scheme, Theme};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const THEME: Theme = Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER);

/// Allocations `f` makes on this thread, and its result.
fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

#[test]
fn the_counter_counts_a_planted_allocation() {
    let (planted, ()) = allocations(|| drop(std::hint::black_box(Box::new(7_u64))));
    assert_eq!(planted, 1);
}

#[test]
fn a_warm_hover_press_and_click_allocate_nothing() {
    let (first, mut w) = allocations(|| {
        Window::new(
            &THEME,
            &[Spec::new(0), Spec::new(1).finish(Finish::Primary)],
            &[],
            2.0,
        )
    });
    assert!(first > 0, "the first frame mounts everything: the control");
    let k = w.keys();
    let (a, b) = (w.at(k[0], 0.5, 0.5), w.at(k[1], 0.5, 0.5));
    let away = w.at(k[0], 0.5, 1.5);
    let round = |w: &mut Window| {
        w.send(&[move_to(a)]);
        w.send(&[down(a)]);
        w.send(&[up(a)]);
        w.send(&[move_to(b)]);
        w.send(&click(b));
        w.send(&tab());
        w.send(&[move_to(away)]);
    };
    let rebinds = [
        vec![
            Spec::new(0).finish(Finish::SmokedCrimson),
            Spec::new(1).finish(Finish::Primary),
        ],
        vec![
            Spec::new(0).finish(Finish::SmokedCrimson),
            Spec::new(1).enabled(false),
        ],
        vec![Spec::new(0), Spec::new(1).finish(Finish::Primary)],
    ];
    for _ in 0..3 {
        round(&mut w);
        for keys in &rebinds {
            w.set_keys(keys);
        }
    }
    let steps: [(&str, Vec<_>); 6] = [
        ("hover", vec![move_to(a)]),
        ("press", vec![down(a)]),
        ("release and click", vec![up(a)]),
        ("hover the dome", vec![move_to(b)]),
        ("click the dome", click(b).to_vec()),
        ("Tab", tab().to_vec()),
    ];
    for (step, inputs) in steps {
        let (allocs, visits) = allocations(|| w.send(&inputs));
        assert_eq!(allocs, 0, "{step}");
        assert!(
            visits.lane(PAINT) >= 1,
            "{step} repainted a key: {visits:?}"
        );
    }
    assert_eq!(w.clicks().len(), 2 * 3 + 2, "every click fired");
    for (step, keys) in ["finish", "disable", "enable and finish"]
        .into_iter()
        .zip(rebinds)
    {
        w.stage_keys(keys);
        let (allocs, visits) = allocations(|| w.frame());
        assert_eq!(allocs, 0, "{step}");
        assert_eq!(
            visits.lane(BUILD),
            1,
            "{step} rebuilt the screen: {visits:?}"
        );
        assert!(
            visits.lane(PAINT) >= 1,
            "{step} repainted a key: {visits:?}"
        );
    }
    let stats = w.phases.paint_stats();
    assert_eq!(stats.over_reserve, 0, "a Paint drew past its reserve");
    assert_eq!(stats.chunk_moves, 0, "a key's chunk moved");
    assert!(
        stats.writes > 0,
        "the control: the keys' segments were written"
    );
}
