//! Zero-allocation steady-frame proofs for `MT-31` (`Keymap` and `Legend`),
//! counted by `kui-counters`' global allocator on this thread.
//!
//! Positive controls: a planted `Box::new(7_u64)` counts `1` allocation, a
//! legend label never drawn before allocates `> 0` (its first shape), and
//! cold Frame 1 allocates `> 0`.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::{ByPtr, Latest, LatestTx, Local};
use kui_core::input::Modifiers;

use kui_core::phase::{BUILD, Config, MEASURE, PAINT, PLACE, Phases, StateId, TextConfig};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::{
    Component, InlineText, Keymap, KeymapRow, KeymapState, Legend, ModText, Root, Theme, Tone, Ui,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const THEME: Theme = kui_widgets::probe::THEME;

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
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

fn inline32(s: &str) -> InlineText<32> {
    InlineText::<32>::from_str_truncating(s)
}

kui_core::state! {
    struct AllocModel {
        build_bump: Local<u32>,
        mods: Local<Modifiers>,
        latest_mods: Latest<Modifiers>,
        #[cells(label_at)]
        labels: [Local<ModText<32>>; 4],
        #[cells(state_at)]
        states: [Local<KeymapState>; 4],
        #[cells(leg_label_at)]
        leg_labels: [Local<InlineText<32>>; 3],
        #[cells(leg_alt_at)]
        leg_alts: [Local<InlineText<32>>; 3],
        #[cells(leg_state_at)]
        leg_states: [Local<KeymapState>; 3],
    }
}

#[derive(PartialEq)]
struct AllocScreen {
    st: StateId<AllocModel>,
    key_style: StyleId,
    label_style: StyleId,
    shared_sheet: ByPtr<Arc<[KeymapRow]>>,
}

impl Component for AllocScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        // Read build_bump so a test can also verify 0-alloc warm Build on shared rows.
        let _ = *ui.read(&ui.state(self.st).build_bump);
        let sheet_rows = [
            KeymapRow::of(
                "B",
                AllocModel::label_at(self.st, 0),
                AllocModel::state_at(self.st, 0),
            ),
            KeymapRow::of(
                "S",
                AllocModel::label_at(self.st, 1),
                AllocModel::state_at(self.st, 1),
            ),
            KeymapRow::of(
                "X",
                AllocModel::label_at(self.st, 2),
                AllocModel::state_at(self.st, 2),
            ),
            KeymapRow::of(
                "F",
                AllocModel::label_at(self.st, 3),
                AllocModel::state_at(self.st, 3),
            ),
        ];
        let leg_items = [
            KeymapRow::of(
                "B",
                AllocModel::leg_label_at(self.st, 0),
                AllocModel::leg_state_at(self.st, 0),
            )
            .on_shift_with_key("⇧B", AllocModel::leg_alt_at(self.st, 0)),
            KeymapRow::of(
                "S",
                AllocModel::leg_label_at(self.st, 1),
                AllocModel::leg_state_at(self.st, 1),
            )
            .on_shift(AllocModel::leg_alt_at(self.st, 1)),
            KeymapRow::of(
                "?",
                AllocModel::leg_label_at(self.st, 2),
                AllocModel::leg_state_at(self.st, 2),
            ),
        ];
        ui.column().gap(8.0).show(|ui| {
            ui.add(
                Keymap::new(&sheet_rows, self.key_style, self.label_style)
                    .modifiers(AllocModel::mods(self.st))
                    .key_chars(3)
                    .label_chars(18),
            );
            ui.add(
                Legend::new(&leg_items, self.key_style, self.label_style)
                    .modifiers(AllocModel::latest_mods(self.st))
                    .label_chars(16),
            );
            ui.add(Keymap::shared(
                self.shared_sheet.share(),
                self.key_style,
                self.label_style,
            ));
        });
    }
}

struct WarmRig {
    phases: Phases,
    st: StateId<AllocModel>,
    latest_mods_tx: LatestTx<Modifiers>,
    delta: FrameDelta,
}

fn build_warm_rig() -> WarmRig {
    let mut declared = DeclaredStyles::new();
    let key_style = declared.declare(&TextStyle::default().font_size(11.0).single_line());
    let label_style = declared.declare(&TextStyle::default().font_size(13.0).single_line());
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));

    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(800, 600, 1.0);
    let (lm, mut latest_mods_tx) = Latest::new(unrooted.lease().changes(), Modifiers::NONE);
    let st = unrooted.lease().insert_state(|cx| AllocModel {
        build_bump: cx.local(0),
        mods: cx.local(Modifiers::NONE),
        latest_mods: lm,
        labels: [
            cx.local(ModText::<32>::new("Zoom @ 100.00").shift("Zoom @ 100.25")),
            cx.local(ModText::<32>::new("Scale @ 100.25").shift("Scale @ 100.00")),
            cx.local(ModText::<32>::new("Cancel All")),
            cx.local(ModText::<32>::new("Refresh")),
        ],
        states: [
            cx.local(KeymapState::READY.with_tone(Tone::Positive)),
            cx.local(KeymapState::READY.with_tone(Tone::Negative)),
            cx.local(KeymapState::READY),
            cx.local(KeymapState::READY),
        ],
        leg_labels: [
            cx.local(inline32("Save Draft")),
            cx.local(inline32("Send Now")),
            cx.local(inline32("Help")),
        ],
        leg_alts: [
            cx.local(inline32("Save Copy")),
            cx.local(inline32("Send Later")),
            cx.local(inline32("")),
        ],
        leg_states: [
            cx.local(KeymapState::READY),
            cx.local(KeymapState::READY),
            cx.local(KeymapState::READY),
        ],
    });

    // 12 rows (> INLINE_ROW_CAP = 8) shared by ByPtr so warm Build allocates 0!
    let shared_sheet: ByPtr<Arc<[KeymapRow]>> = ByPtr::new(Arc::from(
        (0..12)
            .map(|i| KeymapRow::text(if i < 9 { "1" } else { "F1" }, "Shared Action"))
            .collect::<Vec<_>>(),
    ));

    let mut phases = unrooted.root(Root::new(AllocScreen {
        st,
        key_style,
        label_style,
        shared_sheet,
    }));
    {
        let mut lease = phases.lease();
        let themes = THEME.install(&mut lease);
        assert!(Root::<AllocScreen>::set_look(&mut lease, themes.look()));
    }
    let mut delta = FrameDelta::with_capacity(CAP);

    // Positive control 2: cold first frame allocates > 0.
    let (cold_allocs, _) = allocations(|| phases.frame(true, &mut delta));
    assert!(cold_allocs > 0, "cold first frame should allocate");
    phases.rehover(Instant::now());

    // Warm up every glyph/state/modifier path once so shape caches are populated.
    let warmup_states = [
        KeymapState::DISABLED,
        KeymapState::ACTIVE,
        KeymapState::BLOCKED,
        KeymapState::READY,
    ];
    for state in warmup_states {
        phases.lease().update(st, |m, marks| {
            m.states[0].set(marks, state);
            m.leg_states[0].set(marks, state);
        });
        delta.reset();
        let _ = phases.frame(false, &mut delta);
    }
    for mods in [Modifiers::SHIFT, Modifiers::NONE] {
        phases.lease().update(st, |m, marks| {
            m.mods.set(marks, mods);
        });
        let _ = latest_mods_tx.store(mods);
        delta.reset();
        let _ = phases.frame(false, &mut delta);
    }
    for label in ["Zoom @ 100.50", "Zoom @ 100.00"] {
        phases.lease().update(st, |m, marks| {
            m.labels[0].set(marks, ModText::<32>::new(label).shift("Zoom @ 100.25"));
            m.leg_labels[0].set(marks, inline32(label));
        });
        delta.reset();
        let _ = phases.frame(false, &mut delta);
    }
    phases.lease().update(st, |m, marks| {
        m.build_bump.set(marks, 1);
    });
    delta.reset();
    let _ = phases.frame(false, &mut delta);

    WarmRig {
        phases,
        st,
        latest_mods_tx,
        delta,
    }
}

/// Set the legend's first label to `text` and run one frame: its lanes and
/// deferred count.
fn tick_legend_label(rig: &mut WarmRig, text: &str) -> ([u64; 4], usize) {
    rig.phases.lease().update(rig.st, |m, marks| {
        m.leg_labels[0].set(marks, inline32(text));
    });
    rig.delta.reset();
    let before = rig.phases.visits();
    let frame = rig.phases.frame(false, &mut rig.delta);
    let v = rig.phases.visits().since(before);
    (
        [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
        frame.deferred,
    )
}

#[test]
fn steady_keymap_and_legend_frames_allocate_zero() {
    // Positive control 1: planted Box::new counts >= 1.
    let (ctrl_allocs, boxed) = allocations(|| Box::new(7_u64));
    assert!(ctrl_allocs >= 1, "Counting allocator must observe Box::new");
    drop(boxed);

    let mut rig = build_warm_rig();

    // 1. Per-row state flips on Keymap: exact 0 allocs, [0, 0, 0, 1] lanes.
    for state in [
        KeymapState::DISABLED,
        KeymapState::ACTIVE,
        KeymapState::BLOCKED,
        KeymapState::READY,
    ] {
        let (allocs, (v, def)) = allocations(|| {
            rig.phases.lease().update(rig.st, |m, marks| {
                m.states[0].set(marks, state);
            });
            rig.delta.reset();
            let before = rig.phases.visits();
            let frame = rig.phases.frame(false, &mut rig.delta);
            (rig.phases.visits().since(before), frame.deferred)
        });
        assert_eq!(allocs, 0, "state flip {state:?} must allocate 0");
        assert_eq!(def, 0);
        assert_eq!(
            [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
            [0, 0, 0, 1]
        );
        assert_eq!(rig.phases.paint_stats().over_reserve, 0);
        assert_eq!(rig.phases.paint_stats().chunk_moves, 0);
    }

    // 2. Per-row live label update on Legend: exact 0 allocs, [0, 0, 0, 1] lanes.
    for text in ["Zoom @ 100.50", "Zoom @ 100.00"] {
        let (allocs, (v, def)) = allocations(|| {
            rig.phases.lease().update(rig.st, |m, marks| {
                m.leg_labels[0].set(marks, inline32(text));
            });
            rig.delta.reset();
            let before = rig.phases.visits();
            let frame = rig.phases.frame(false, &mut rig.delta);
            (rig.phases.visits().since(before), frame.deferred)
        });
        assert_eq!(allocs, 0, "legend label tick '{text}' must allocate 0");
        assert_eq!(def, 0);
        assert_eq!(
            [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
            [0, 0, 0, 1]
        );
        assert_eq!(rig.phases.paint_stats().over_reserve, 0);
        assert_eq!(rig.phases.paint_stats().chunk_moves, 0);
    }

    // 2b. Control: the 0 above holds for values already in the shape cache. A
    // value never drawn before is shaped in Paint, which allocates; drawn
    // again it allocates 0. One item repaints either way, with 0 B/M/P.
    let fresh = "Zoom @ 100.37";
    let (first, (v, def)) = allocations(|| tick_legend_label(&mut rig, fresh));
    eprintln!("never-seen legend label '{fresh}': {first} allocations");
    assert!(
        first > 0,
        "a never-seen label shapes in Paint and allocates; if this is 0, widen the keymap \
         module doc's allocation claim"
    );
    assert_eq!((v, def), ([0, 0, 0, 1], 0));
    let (warm, _) = allocations(|| tick_legend_label(&mut rig, "Zoom @ 100.00"));
    assert_eq!(warm, 0);
    let (again, (v, def)) = allocations(|| tick_legend_label(&mut rig, fresh));
    assert_eq!(again, 0, "'{fresh}' drawn a second time must allocate 0");
    assert_eq!((v, def), ([0, 0, 0, 1], 0));

    // 3. Holding and releasing Shift on Local<Modifiers> (Keymap): exact 0 allocs, 0 B/M/P.
    for mods in [Modifiers::SHIFT, Modifiers::NONE] {
        let (allocs, (v, def)) = allocations(|| {
            rig.phases.lease().update(rig.st, |m, marks| {
                m.mods.set(marks, mods);
            });
            rig.delta.reset();
            let before = rig.phases.visits();
            let frame = rig.phases.frame(false, &mut rig.delta);
            (rig.phases.visits().since(before), frame.deferred)
        });
        assert_eq!(allocs, 0, "Local<Modifiers> flip {mods:?} must allocate 0");
        assert_eq!(def, 0);
        assert_eq!(
            [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
            [0, 0, 0, 4]
        );
        assert_eq!(rig.phases.paint_stats().over_reserve, 0);
        assert_eq!(rig.phases.paint_stats().chunk_moves, 0);
    }

    // 4. Holding and releasing Shift on Latest<Modifiers> (Legend): exact 0 allocs, 0 B/M/P, 2 Paints.
    for mods in [Modifiers::SHIFT, Modifiers::NONE] {
        let (allocs, (v, def)) = allocations(|| {
            assert!(rig.latest_mods_tx.store(mods));
            rig.delta.reset();
            let before = rig.phases.visits();
            let frame = rig.phases.frame(false, &mut rig.delta);
            (rig.phases.visits().since(before), frame.deferred)
        });
        assert_eq!(allocs, 0, "Latest<Modifiers> flip {mods:?} must allocate 0");
        assert_eq!(def, 0);
        assert_eq!(
            [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
            [0, 0, 0, 2]
        );
        assert_eq!(rig.phases.paint_stats().over_reserve, 0);
        assert_eq!(rig.phases.paint_stats().chunk_moves, 0);
    }

    // 5. Warm parent Build (including 12-row Keymap::shared): exact 0 allocs!
    let (build_allocs, (_, def)) = allocations(|| {
        rig.phases.lease().update(rig.st, |m, marks| {
            m.build_bump.set(marks, 2);
        });
        rig.delta.reset();
        let before = rig.phases.visits();
        let frame = rig.phases.frame(false, &mut rig.delta);
        (rig.phases.visits().since(before), frame.deferred)
    });
    assert_eq!(
        build_allocs, 0,
        "warm Build with inline <= 8 rows and 12-row Keymap::shared must allocate 0"
    );
    assert_eq!(def, 0);
}
