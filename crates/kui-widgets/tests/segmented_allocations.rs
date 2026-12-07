//! Zero-allocation steady-frame proofs for `MT-19` (`Segmented` and `Hint`),
//! counted by `kui-counters`' global allocator on this thread.
//!
//! Positive controls: a planted `Box::new(7_u64)` counts `1` allocation, and
//! cold Frame 1 allocates `> 0`.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text as InputText,
};
use kui_core::node::NodeId;
use kui_core::phase::{
    Action, ActionCx, BUILD, Config, MEASURE, PAINT, PLACE, Phases, Rd, StateId, TextConfig, lane,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::{Component, Hint, InlineText, Root, Seg, Segmented, SegmentedState, Theme, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const THEME: Theme = kui_widgets::probe::THEME;

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 128 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 128,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

fn inline8(s: &str) -> InlineText<8> {
    let mut t = InlineText::<8>::new();
    t.try_push_str(s).expect("fits InlineText<8>");
    t
}

kui_core::state! {
    struct AllocModel {
        seg_state: SegmentedState,
        sel: Local<u8>,
        blocked: Local<u32>,
        count: Local<u8>,
        #[cells(label_at)]
        labels: [Local<InlineText<8>>; 4],
        #[cells(hint_at)]
        hints: [Local<InlineText<8>>; 4],
    }
}

fn on_select(cx: &mut ActionCx<'_>, st: StateId<AllocModel>, (): (), idx: u8) {
    cx.update(st, |m, marks| {
        if (*m.blocked.current() & (1u32 << idx)) == 0 {
            m.sel.set(marks, idx);
        }
    });
}

#[derive(PartialEq)]
struct AllocScreen {
    st: StateId<AllocModel>,
    seg_style: StyleId,
    hint_style: StyleId,
}

impl Component for AllocScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let segs = [
            Seg::of(AllocModel::label_at(self.st, 0)),
            Seg::of(AllocModel::label_at(self.st, 1)),
            Seg::of(AllocModel::label_at(self.st, 2)),
            Seg::of(AllocModel::label_at(self.st, 3)),
        ];
        let hints = [
            Hint::of(AllocModel::hint_at(self.st, 0), self.hint_style),
            Hint::of(AllocModel::hint_at(self.st, 1), self.hint_style),
            Hint::of(AllocModel::hint_at(self.st, 2), self.hint_style),
            Hint::of(AllocModel::hint_at(self.st, 3), self.hint_style),
        ];
        ui.add(
            Segmented::of(
                AllocModel::seg_state(self.st),
                AllocModel::sel(self.st),
                &segs,
                self.seg_style,
            )
            .blocked(AllocModel::blocked(self.st))
            .count_of(AllocModel::count(self.st))
            .hints(&hints)
            .chars(4)
            .on_change(Action::new(self.st, (), on_select)),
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

struct WarmRig {
    phases: Phases,
    st: StateId<AllocModel>,
    delta: FrameDelta,
    pending: Pending,
    p1: Point,
}

fn build_warm_rig() -> WarmRig {
    let mut declared = DeclaredStyles::new();
    let seg_style = declared.declare(&TextStyle::default().font_size(14.0).single_line());
    let hint_style = declared.declare(&TextStyle::default().font_size(11.0).single_line());
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));

    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(640, 120, 1.0);
    let st = unrooted.lease().insert_state(|cx| AllocModel {
        seg_state: SegmentedState::new(cx),
        sel: cx.local(0),
        blocked: cx.local(0),
        count: cx.local(3),
        labels: [
            cx.local(inline8("1")),
            cx.local(inline8("2")),
            cx.local(inline8("5")),
            cx.local(inline8("10")),
        ],
        hints: [
            cx.local(inline8("1")),
            cx.local(inline8("2")),
            cx.local(inline8("3")),
            cx.local(inline8("4")),
        ],
    });
    let mut phases = unrooted.root(Root::new(AllocScreen {
        st,
        seg_style,
        hint_style,
    }));
    {
        let mut lease = phases.lease();
        let themes = THEME.install(&mut lease);
        assert!(Root::<AllocScreen>::set_look(&mut lease, themes.look()));
    }
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();

    // Positive control 2: cold first frame allocates > 0.
    let (cold_allocs, _) = allocations(|| phases.frame(true, &mut delta));
    assert!(cold_allocs > 0, "cold first frame should allocate");
    phases.rehover(Instant::now());

    let seg_parent = phases
        .nodes()
        .children(phases.root())
        .unwrap()
        .iter()
        .next()
        .unwrap();
    let kids: Vec<NodeId> = phases
        .nodes()
        .children(seg_parent)
        .unwrap()
        .iter()
        .collect();
    let p0 = center_of(&phases, kids[1]);
    let p1 = center_of(&phases, kids[2]);

    // Warm up every state/string/input path once so shape caches and event queues are settled.
    let warmup_inputs: &[&[Input]] = &[
        &click(p1),
        &click(p0),
        &key_tap(NamedKey::Tab),
        &key_tap(NamedKey::ArrowRight),
        &key_tap(NamedKey::ArrowLeft),
    ];
    for inputs in warmup_inputs {
        for &inp in *inputs {
            pending.push(inp);
        }
        phases.dispatch(&mut pending, Instant::now());
        delta.reset();
        let _ = phases.frame(false, &mut delta);
        phases.rehover(Instant::now());
    }
    for (lbl, hnt, cnt, blk) in [("25", "9", 4u8, 0b100u32), ("5", "3", 3u8, 0u32)] {
        let _ = phases.lease().update(st, |m, marks| {
            m.labels[2].set(marks, inline8(lbl));
            m.hints[2].set(marks, inline8(hnt));
            m.count.set(marks, cnt);
            m.blocked.set(marks, blk);
        });
        delta.reset();
        let _ = phases.frame(false, &mut delta);
        phases.rehover(Instant::now());
    }

    WarmRig {
        phases,
        st,
        delta,
        pending,
        p1,
    }
}

fn measure_input_step(rig: &mut WarmRig, inputs: &[Input]) -> (u64, kui_core::visits::Visits) {
    allocations(|| {
        let before = rig.phases.visits();
        for &inp in inputs {
            rig.pending.push(inp);
        }
        rig.phases.dispatch(&mut rig.pending, Instant::now());
        rig.delta.reset();
        let f = rig.phases.frame(false, &mut rig.delta);
        assert_eq!(f.deferred, 0);
        rig.phases.visits().since(before)
    })
}

fn measure_state_step<R>(
    rig: &mut WarmRig,
    edit: impl FnOnce(&mut AllocModel, &mut kui_core::phase::Marks) -> R,
) -> (u64, kui_core::visits::Visits) {
    allocations(|| {
        let before = rig.phases.visits();
        let _ = rig.phases.lease().update(rig.st, edit);
        rig.delta.reset();
        let f = rig.phases.frame(false, &mut rig.delta);
        assert_eq!(f.deferred, 0);
        rig.phases.visits().since(before)
    })
}

#[test]
fn warm_segmented_flips_masks_cells_and_count_changes_allocate_nothing() {
    // Positive control 1: allocator counts a planted heap allocation.
    let (planted, boxed) = allocations(|| Box::new(7_u64));
    assert_eq!(planted, 1, "counting allocator must observe planted Box");
    drop(boxed);

    let mut rig = build_warm_rig();

    // 1. Warm selection flip via click: 0 allocs, 0 B/M/P!
    let click_p1 = click(rig.p1);
    let (click_allocs, click_visits) = measure_input_step(&mut rig, &click_p1);
    assert_eq!(click_allocs, 0, "click flip must allocate nothing");
    assert_eq!(
        [
            click_visits.lane(BUILD),
            click_visits.lane(MEASURE),
            click_visits.lane(PLACE),
        ],
        [0, 0, 0]
    );
    assert!(click_visits.lane(PAINT) > 0);
    assert_eq!(rig.phases.paint_stats().over_reserve, 0);
    assert_eq!(rig.phases.paint_stats().chunk_moves, 0);

    // 2. Warm selection flip via keyboard arrow: 0 allocs, 0 B/M/P!
    let _ = measure_input_step(&mut rig, &key_tap(NamedKey::Tab));
    let (arrow_allocs, arrow_visits) = measure_input_step(&mut rig, &key_tap(NamedKey::ArrowLeft));
    assert_eq!(arrow_allocs, 0, "arrow flip must allocate nothing");
    assert_eq!(
        [
            arrow_visits.lane(BUILD),
            arrow_visits.lane(MEASURE),
            arrow_visits.lane(PLACE),
        ],
        [0, 0, 0]
    );

    // 3. Warm blocked mask flip: 0 allocs, 0 B/M/P!
    let (mask_allocs, mask_visits) =
        measure_state_step(&mut rig, |m, marks| m.blocked.set(marks, 0b100));
    assert_eq!(mask_allocs, 0, "blocked mask flip must allocate nothing");
    assert_eq!(
        [
            mask_visits.lane(BUILD),
            mask_visits.lane(MEASURE),
            mask_visits.lane(PLACE),
        ],
        [0, 0, 0]
    );

    // 4. Warm label cell update with .chars(4): 0 allocs, 0 B/M/P, 1 Paint!
    let (label_allocs, label_visits) =
        measure_state_step(&mut rig, |m, marks| m.labels[2].set(marks, inline8("25")));
    assert_eq!(label_allocs, 0, "label cell update must allocate nothing");
    assert_eq!(
        [
            label_visits.lane(BUILD),
            label_visits.lane(MEASURE),
            label_visits.lane(PLACE),
            label_visits.lane(PAINT),
        ],
        [0, 0, 0, 1]
    );

    // 5. Warm hint cell update: 0 allocs, 0 Build, 0 Place, 1 Paint!
    let (hint_allocs, hint_visits) =
        measure_state_step(&mut rig, |m, marks| m.hints[2].set(marks, inline8("9")));
    assert_eq!(hint_allocs, 0, "hint cell update must allocate nothing");
    assert_eq!(hint_visits.lane(BUILD), 0);
    assert_eq!(hint_visits.lane(PLACE), 0);
    assert_eq!(hint_visits.lane(PAINT), 1);

    // 6. Warm count change (3 -> 4): 0 allocs, 0 Build!
    let (count_allocs, count_visits) =
        measure_state_step(&mut rig, |m, marks| m.count.set(marks, 4));
    assert_eq!(count_allocs, 0, "count change must allocate nothing");
    assert_eq!(count_visits.lane(BUILD), 0);
    assert_eq!(rig.phases.paint_stats().over_reserve, 0);
    assert_eq!(rig.phases.paint_stats().chunk_moves, 0);
}
