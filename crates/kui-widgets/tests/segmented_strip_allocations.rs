//! Zero-allocation steady-state proof for `MT-20`: [`Segmented`]
//! (`Variant::Strip`) on both fitting and 10-segment overflowing strips,
//! paired with positive controls.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text as InputText,
};
use kui_core::layout::{Size, SizedBox};
use kui_core::node::NodeId;
use kui_core::phase::{
    Action, ActionCx, BUILD, Config, MEASURE, PAINT, PLACE, Phases, Rd, StateId, TextConfig, lane,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::{Component, Root, Seg, Segmented, SegmentedState, Theme, Ui, Variant};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

fn allocations<T>(f: impl FnOnce() -> T) -> (u64, T) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

const THEME: Theme = Theme::new(
    kui_widgets::probe::SCHEME,
    kui_widgets::probe::PALETTE,
    &kui_widgets::probe::FEEL,
);

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};

const TEN_EXPIRIES: [&str; 10] = [
    "JAN 17", "JAN 24", "JAN 31", "FEB 07", "FEB 14", "FEB 21", "FEB 28", "MAR 07", "MAR 14",
    "MAR 21",
];

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

kui_core::state! {
    struct StripAllocModel {
        seg_state: SegmentedState,
        sel: Local<u8>,
        count: Local<u8>,
    }
}

fn on_select(cx: &mut ActionCx<'_>, st: StateId<StripAllocModel>, (): (), index: u8) {
    cx.update(st, |m, marks| {
        m.sel.set(marks, index);
    });
}

#[derive(PartialEq)]
struct StripAllocScreen {
    st: StateId<StripAllocModel>,
    style: StyleId,
    max_w: f32,
}

impl Component for StripAllocScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let segs: Vec<Seg> = TEN_EXPIRIES.iter().map(|&s| Seg::new(s)).collect();
        ui.sized(
            SizedBox::new(Size::ZERO, Size::new(self.max_w, f32::INFINITY)),
            |ui| {
                ui.add(
                    Segmented::of(
                        StripAllocModel::seg_state(self.st),
                        StripAllocModel::sel(self.st),
                        &segs,
                        self.style,
                    )
                    .variant(Variant::Strip)
                    .count_of(StripAllocModel::count(self.st))
                    .on_change(Action::new(self.st, (), on_select)),
                );
            },
        );
    }
}

fn bounds_of(phases: &Phases, node: NodeId) -> [f32; 4] {
    let nodes = phases.nodes();
    let [_, _, width, height] = phases.rect(node).expect("laid out");
    let (mut origin_x, mut origin_y) = (0.0, 0.0);
    let mut at = Some(node);
    while let Some(id) = at {
        let rect = phases.rect(id).expect("laid out");
        origin_x += rect[0];
        origin_y += rect[1];
        at = nodes.node(id).and_then(|n| n.parent());
    }
    [origin_x, origin_y, origin_x + width, origin_y + height]
}

fn center_of(phases: &Phases, node: NodeId) -> Point {
    let [x0, y0, x1, y1] = bounds_of(phases, node);
    Point::new(0.5 * (x0 + x1), 0.5 * (y0 + y1))
}

fn key_tap(named: NamedKey) -> [Input; 2] {
    let now = Instant::now();
    let mk = |pressed| Input::Key {
        key: Key::Named(named),
        scancode: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: InputText::EMPTY,
        command: None,
        stamp: Stamp::at(now),
    };
    [mk(true), mk(false)]
}

fn click(at: Point) -> [Input; 2] {
    let now = Instant::now();
    [
        Input::Down {
            button: Pointer::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp: Stamp::at(now),
        },
        Input::Up {
            button: Pointer::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp: Stamp::at(now),
        },
    ]
}

struct StripRig {
    phases: Phases,
    st: StateId<StripAllocModel>,
    delta: FrameDelta,
    pending: Pending,
    prev_pt: Point,
    next_pt: Point,
}

fn build_rig(max_w: f32, init_count: u8) -> StripRig {
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(&TextStyle::default().font_size(14.0).single_line());
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));

    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(960, 120, 1.0);
    let st = unrooted.lease().insert_state(|cx| StripAllocModel {
        seg_state: SegmentedState::new(cx),
        sel: cx.local(0),
        count: cx.local(init_count),
    });
    let mut phases = unrooted.root(Root::new(StripAllocScreen { st, style, max_w }));
    {
        let mut lease = phases.lease();
        let themes = THEME.install(&mut lease);
        assert!(Root::<StripAllocScreen>::set_look(
            &mut lease,
            themes.look()
        ));
    }
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();

    // Positive control 2: cold first frame allocates > 0.
    let (cold_allocs, _) = allocations(|| phases.frame(true, &mut delta));
    assert!(cold_allocs > 0, "cold first frame should allocate");
    phases.rehover(Instant::now());

    let sized = phases
        .nodes()
        .children(phases.root())
        .unwrap()
        .iter()
        .next()
        .unwrap();
    let strip = phases
        .nodes()
        .children(sized)
        .unwrap()
        .iter()
        .next()
        .unwrap();
    let kids: Vec<NodeId> = phases.nodes().children(strip).unwrap().iter().collect();
    let prev_pt = center_of(&phases, kids[11]);
    let next_pt = center_of(&phases, kids[12]);

    // Warm up every state, input, paging, and count path so glyph/edge caches are settled.
    let warm_inputs: &[&[Input]] = &[
        &key_tap(NamedKey::Tab),
        &key_tap(NamedKey::ArrowRight),
        &key_tap(NamedKey::End),
        &key_tap(NamedKey::Home),
        &click(next_pt),
        &click(prev_pt),
    ];
    for inputs in warm_inputs {
        for &inp in *inputs {
            pending.push(inp);
        }
        phases.dispatch(&mut pending, Instant::now());
        delta.reset();
        let _ = phases.frame(false, &mut delta);
        phases.rehover(Instant::now());
    }
    for (sel, cnt) in [(8u8, 9u8), (1u8, init_count), (0u8, init_count)] {
        let _ = phases.lease().update(st, |m, marks| {
            m.sel.set(marks, sel);
            m.count.set(marks, cnt);
        });
        delta.reset();
        let _ = phases.frame(false, &mut delta);
        phases.rehover(Instant::now());
    }

    StripRig {
        phases,
        st,
        delta,
        pending,
        prev_pt,
        next_pt,
    }
}

fn measure_input(rig: &mut StripRig, inputs: &[Input]) -> (u64, kui_core::visits::Visits) {
    allocations(|| {
        let before = rig.phases.visits();
        for &inp in inputs {
            rig.pending.push(inp);
        }
        rig.phases.dispatch(&mut rig.pending, Instant::now());
        rig.delta.reset();
        let frame = rig.phases.frame(false, &mut rig.delta);
        assert_eq!(frame.deferred, 0);
        rig.phases.visits().since(before)
    })
}

fn measure_state<R>(
    rig: &mut StripRig,
    edit: impl FnOnce(&mut StripAllocModel, &mut kui_core::phase::Marks) -> R,
) -> (u64, kui_core::visits::Visits) {
    allocations(|| {
        let before = rig.phases.visits();
        let _ = rig.phases.lease().update(rig.st, edit);
        rig.delta.reset();
        let frame = rig.phases.frame(false, &mut rig.delta);
        assert_eq!(frame.deferred, 0);
        rig.phases.visits().since(before)
    })
}

#[test]
fn warm_strip_windowing_paging_and_flips_allocate_nothing() {
    // Positive control 1: counting allocator observes a planted heap Box.
    let (planted, boxed) = allocations(|| Box::new(42_u64));
    assert_eq!(planted, 1, "counting allocator must observe planted Box");
    drop(boxed);

    // 1. Fitting strip (4 visible in 600 pt): 0 allocs, exact [0, 0, 0] B/M/P on flip!
    let mut fit = build_rig(600.0, 4);
    let (fit_allocs, fit_visits) = measure_state(&mut fit, |m, marks| m.sel.set(marks, 1));
    assert_eq!(fit_allocs, 0, "fitting strip flip must allocate nothing");
    assert_eq!(
        [
            fit_visits.lane(BUILD),
            fit_visits.lane(MEASURE),
            fit_visits.lane(PLACE),
        ],
        [0, 0, 0]
    );
    assert!(fit_visits.lane(PAINT) > 0);
    assert_eq!(fit.phases.paint_stats().over_reserve, 0);
    assert_eq!(fit.phases.paint_stats().chunk_moves, 0);

    // 2. Overflowing 10-segment strip (300 pt): 0 allocs on in-window flip, End/Home jump,
    // ‹/› paging, and count change!
    let mut ov = build_rig(300.0, 8);
    let (in_allocs, in_visits) = measure_state(&mut ov, |m, marks| m.sel.set(marks, 1));
    assert_eq!(in_allocs, 0, "in-window strip flip must allocate nothing");
    assert_eq!(in_visits.lane(BUILD), 0);
    assert_eq!(in_visits.lane(PLACE), 0);

    let (end_allocs, end_visits) = measure_input(&mut ov, &key_tap(NamedKey::End));
    assert_eq!(end_allocs, 0, "End window shift must allocate nothing");
    assert_eq!(end_visits.lane(BUILD), 0);

    let (home_allocs, home_visits) = measure_input(&mut ov, &key_tap(NamedKey::Home));
    assert_eq!(home_allocs, 0, "Home window shift must allocate nothing");
    assert_eq!(home_visits.lane(BUILD), 0);

    let next_click = click(ov.next_pt);
    let (next_allocs, next_visits) = measure_input(&mut ov, &next_click);
    assert_eq!(next_allocs, 0, "› page click must allocate nothing");
    assert_eq!(next_visits.lane(BUILD), 0);

    let prev_click = click(ov.prev_pt);
    let (prev_allocs, prev_visits) = measure_input(&mut ov, &prev_click);
    assert_eq!(prev_allocs, 0, "‹ page click must allocate nothing");
    assert_eq!(prev_visits.lane(BUILD), 0);

    let (cnt_allocs, cnt_visits) = measure_state(&mut ov, |m, marks| m.count.set(marks, 9));
    assert_eq!(cnt_allocs, 0, "strip count change must allocate nothing");
    assert_eq!(cnt_visits.lane(BUILD), 0);

    assert_eq!(ov.phases.paint_stats().over_reserve, 0);
    assert_eq!(ov.phases.paint_stats().chunk_moves, 0);
}
