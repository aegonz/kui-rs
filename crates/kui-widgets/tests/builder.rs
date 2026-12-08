//! Integration tests for the ADR-056 builder surface:
//! `Node<'u, 'k, P>`, `Lay` / `Hinted<W>` / `IntoNode`, `Ui` read helpers
//! (`read`, `latest`, `shared`, `memo`, `state`, `field`, `field_at`), and
//! `Component::view(&self, ui)`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kui_core::cells::{ByPtr, Latest, LatestTx, Local, Shared, SharedTx};
use kui_core::layout::{
    Align2, AlignSelf, Cross, EdgeInsets, Flex, Main, MainSize, ParentData, Size, SizedBox, Track,
};
use kui_core::node::{MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    BUILD, Body, BuildCx, Config, MEASURE, MeasureCx, Memo, PAINT, PLACE, PaintCx, Phases, Rd,
    StateId, lane,
};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::{
    AppRoot, ClipBody, ClippedSurfaceBody, Component, Elevation, Lay, Look, Root, ScrollAxes,
    ScrollBarBody, ScrollFrameBody, ScrollPortBody, ScrollState, SurfaceBody, Ui, Widget,
    WidgetProps,
};

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 16 << 10,
    segments: 32,
    runs: 64,
    edits: 32,
    ids: 64,
};

/// A 10x10 leaf (or fills tight min width/height when constrained) whose Paint
/// reads its props, so props rebinds run Paint while parent-data-only changes
/// that keep size unchanged do not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BoxLeaf(u64);

struct BoxLeafBody;

impl Body for BoxLeafBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let w = if c.min.width > 0.0 { c.min.width } else { 10.0 };
        let h = if c.min.height > 0.0 {
            c.min.height
        } else {
            10.0
        };
        c.constrain(Size::new(w, h))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        let _ = rd.widget::<BoxLeaf>();
    }
}

impl Widget for BoxLeaf {
    type Body = BoxLeafBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::new(1)).segment(SegmentSpec::default())
    }

    fn make() -> BoxLeafBody {
        BoxLeafBody
    }
}

fn children(phases: &Phases, node: NodeId) -> Vec<NodeId> {
    phases
        .nodes()
        .children(node)
        .expect("mounted")
        .iter()
        .collect()
}

fn rect(phases: &Phases, node: NodeId) -> [f32; 4] {
    phases.rect(node).expect("laid out")
}

kui_core::state! {
    struct ParentsState {
        tick: Local<u64>,
        scrollbar: Local<bool>,
    }
}

#[derive(PartialEq)]
struct AllParents {
    st: StateId<ParentsState>,
    scroll: StateId<ScrollState>,
}

impl Component for AllParents {
    fn view(&self, ui: &mut Ui<'_>) {
        const COLS: [Track; 2] = [Track::Fixed(30.0), Track::Fraction(1)];
        let st = ui.state(self.st);
        let _ = *ui.read(&st.tick);
        let show_bar = *ui.read(&st.scrollbar);
        ui.column().gap(4.0).show(|ui| {
            // 0: Flex row with gap, hug, center, main(End) inside 100w stretched column.
            ui.sized(SizedBox::width(100.0)).show(|ui| {
                ui.column().stretch().show(|ui| {
                    ui.row().gap(6.0).hug().center().main(Main::End).show(|ui| {
                        ui.add(BoxLeaf(1));
                        ui.add(BoxLeaf(2));
                    });
                });
            });
            // 1: Stack with align(RIGHT_BOTTOM) and expand inside 50x30 box.
            ui.sized(SizedBox::fixed(Size::new(50.0, 30.0))).show(|ui| {
                ui.stack().align(Align2::RIGHT_BOTTOM).show(|ui| {
                    ui.add(BoxLeaf(3));
                });
            });
            // 2: Stack with expand().
            ui.sized(SizedBox::fixed(Size::new(50.0, 30.0))).show(|ui| {
                ui.stack().expand().show(|ui| {
                    ui.add(BoxLeaf(4));
                });
            });
            // 3: Grid with gap.
            ui.sized(SizedBox::width(100.0)).show(|ui| {
                ui.grid(&COLS).gap(10.0).show(|ui| {
                    ui.add(BoxLeaf(5));
                    ui.add(BoxLeaf(6));
                });
            });
            // 4: Surface with padding override.
            ui.surface(Elevation::Raised)
                .padding(EdgeInsets::all(5.0))
                .show(|ui| {
                    ui.add(BoxLeaf(7));
                });
            // 5: ClippedSurface via `.clipped()` preserving padding and prior `.flex(1)`.
            ui.sized(SizedBox::width(100.0)).show(|ui| {
                ui.row().show(|ui| {
                    ui.surface(Elevation::Bay)
                        .padding(EdgeInsets::all(3.0))
                        .flex(1)
                        .clipped()
                        .show(|ui| {
                            ui.add(BoxLeaf(8));
                        });
                    ui.add(BoxLeaf(12));
                });
            });
            // 6: Clip container.
            ui.clip().show(|ui| {
                ui.add(BoxLeaf(9));
            });
            // 7: AlignBox + Padding + generic Container.
            ui.sized(SizedBox::fixed(Size::new(100.0, 40.0)))
                .show(|ui| {
                    ui.align(Align2::CENTER_CENTER).show(|ui| {
                        ui.padding(EdgeInsets::all(4.0)).show(|ui| {
                            ui.container(Flex::row().main_size(MainSize::Min).cross(Cross::Start))
                                .show(|ui| {
                                    ui.add(BoxLeaf(10));
                                });
                        });
                    });
                });
            // 8: Scroll with axes, chassis, and dynamic scrollbar toggle.
            ui.sized(SizedBox::fixed(Size::new(80.0, 40.0))).show(|ui| {
                ui.scroll(self.scroll)
                    .both()
                    .horizontal()
                    .vertical()
                    .axes(ScrollAxes::Vertical)
                    .chassis(Elevation::Bay)
                    .scrollbar(show_bar)
                    .show(|ui| {
                        ui.add(BoxLeaf(11));
                    });
            });
        });
    }
}

#[test]
fn all_node_parents_and_config_methods_lay_out_as_configured() {
    let cfg = Config {
        nodes: 256,
        rows: 128,
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(400, 400, 1.0);
    let (themes, st, scroll) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| ParentsState {
            tick: cx.local(0),
            scrollbar: cx.local(true),
        });
        let scroll = lease.insert_state(ScrollState::new);
        (themes, st, scroll)
    };
    let mut phases = unrooted.root(themes.root(AllParents { st, scroll }));
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
    delta.reset();

    let col = children(&phases, phases.root())[0];
    let top = children(&phases, col);
    assert_eq!(top.len(), 9);

    // 0: stretched column (100w) holds row with gap(6.0) + main(End):
    // 10 + 6 + 10 = 26 wide, placed at x = 74, 90.
    let stretched = children(&phases, top[0])[0];
    let row0 = children(&phases, stretched)[0];
    let row_kids = children(&phases, row0);
    assert_eq!(rect(&phases, row0)[2], 100.0, "stretch() fills 100w");
    assert_eq!(rect(&phases, row_kids[0])[0], 74.0);
    assert_eq!(rect(&phases, row_kids[1])[0], 90.0);

    // 1: stack align(RIGHT_BOTTOM) inside 50x30 -> child at (40, 20).
    let stack1 = children(&phases, top[1])[0];
    assert_eq!(
        rect(&phases, children(&phases, stack1)[0]),
        [40.0, 20.0, 10.0, 10.0]
    );

    // 2: stack expand() inside 50x30 -> child expanded to 50x30.
    let stack2 = children(&phases, top[2])[0];
    assert_eq!(
        rect(&phases, children(&phases, stack2)[0])[2..],
        [50.0, 30.0]
    );

    // 3: grid([Fixed(30), Fraction(1)]).gap(10) in 100w -> col 0 width 30, col 1 at x=40 width 60.
    let grid = children(&phases, top[3])[0];
    let cells = children(&phases, grid);
    assert_eq!(rect(&phases, cells[0])[2], 30.0);
    assert_eq!(rect(&phases, cells[1])[0], 40.0);
    assert_eq!(rect(&phases, cells[1])[2], 60.0);

    // 4 & 5: Surface + ClippedSurface bodies, insets, and preserved flex hint across `.clipped()`.
    assert!(phases.body::<SurfaceBody>(top[4]).is_some());
    assert_eq!(rect(&phases, children(&phases, top[4])[0])[..2], [5.0, 5.0]);
    let clip_row = children(&phases, top[5])[0];
    let clipped = children(&phases, clip_row)[0];
    assert!(phases.body::<ClippedSurfaceBody>(clipped).is_some());
    assert_eq!(
        rect(&phases, clipped)[2],
        90.0,
        ".flex(1) preserved across .clipped()"
    );
    assert_eq!(
        rect(&phases, children(&phases, clipped)[0])[..2],
        [3.0, 3.0]
    );

    // 6: ClipBody.
    assert!(phases.body::<ClipBody>(top[6]).is_some());

    // 7: AlignBox + Padding(4) around 10x10 -> 18x18 centered in 100x40 at (41, 11).
    let align_node = children(&phases, top[7])[0];
    let pad_node = children(&phases, align_node)[0];
    assert_eq!(rect(&phases, pad_node), [41.0, 11.0, 18.0, 18.0]);

    // 8: Scroll mounts frame + port + bar when scrollbar(true).
    let scroll_frame = children(&phases, top[8])[0];
    assert!(phases.body::<ScrollFrameBody>(scroll_frame).is_some());
    let scroll_kids = children(&phases, scroll_frame);
    assert_eq!(scroll_kids.len(), 2, "port + scrollbar");
    assert!(phases.body::<ScrollPortBody>(scroll_kids[0]).is_some());
    assert!(phases.body::<ScrollBarBody>(scroll_kids[1]).is_some());

    // Equal rebuild keeps every top node; toggling scrollbar unmounts only the bar.
    phases
        .lease()
        .update(st, |s, marks| s.tick.edit(marks, |t| *t += 1));
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(children(&phases, col), top, "every parent node kept");

    phases
        .lease()
        .update(st, |s, marks| s.scrollbar.set(marks, false));
    phases.frame(false, &mut delta);
    assert_eq!(
        children(&phases, scroll_frame),
        [scroll_kids[0]],
        "bar unmounted"
    );
}

kui_core::state! {
    struct HintState {
        flex_weight: Local<u16>,
        use_loose: Local<bool>,
    }
}

#[derive(PartialEq)]
struct HintScreen(StateId<HintState>);

impl Component for HintScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let st = ui.state(self.0);
        let weight = *ui.read(&st.flex_weight);
        let loose = *ui.read(&st.use_loose);
        ui.column().show(|ui| {
            // Row 0: single flex child in 100w + fixed 10w sibling -> always 90w for any tight weight > 0.
            ui.sized(SizedBox::width(100.0)).show(|ui| {
                ui.row().show(|ui| {
                    let pd = if loose {
                        ParentData::loose(weight)
                    } else {
                        ParentData::flex(weight)
                    };
                    ui.add(BoxLeaf(1).key(1).data(pd));
                    ui.add(BoxLeaf(2));
                });
            });
            // Row 1: chained key/flex in both orders + parent flex/loose/data.
            ui.sized(SizedBox::width(100.0)).show(|ui| {
                ui.row().show(|ui| {
                    ui.add(BoxLeaf(10).key(10).flex(1));
                    ui.add(BoxLeaf(11).flex(1).key(11));
                    ui.column().key(12).flex(2).show(|ui| {
                        ui.add(BoxLeaf(12));
                    });
                });
            });
            // Row 2: `Lay::loose` and `Node::loose` + `Lay::data` / `Node::data`.
            ui.sized(SizedBox::width(100.0)).show(|ui| {
                ui.row().show(|ui| {
                    ui.add(BoxLeaf(20).data(ParentData::flex(1)));
                    ui.add(BoxLeaf(22).loose(1));
                    ui.column().loose(1).show(|ui| {
                        ui.add(BoxLeaf(21));
                    });
                });
            });
        });
    }
}

#[test]
fn lay_and_node_hints_chain_in_either_order_and_hints_are_not_props() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(400, 400, 1.0);
    let st = unrooted.lease().insert_state(|cx| HintState {
        flex_weight: cx.local(1),
        use_loose: cx.local(false),
    });
    let mut phases = unrooted.root(Root::new(HintScreen(st)));
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
    delta.reset();

    let col = children(&phases, phases.root())[0];
    let rows = children(&phases, col);
    let r0 = children(&phases, rows[0])[0];
    let r0_kids = children(&phases, r0);
    assert_eq!(rect(&phases, r0_kids[0])[2], 90.0, "tight flex takes 90");

    let r1 = children(&phases, rows[1])[0];
    let r1_kids = children(&phases, r1);
    assert_eq!(
        (
            rect(&phases, r1_kids[0])[2],
            rect(&phases, r1_kids[1])[2],
            rect(&phases, r1_kids[2])[2]
        ),
        (25.0, 25.0, 50.0),
        "key().flex() and flex().key() and Node::flex split 1:1:2"
    );

    let r2 = children(&phases, rows[2])[0];
    let r2_kids = children(&phases, r2);
    assert_eq!(
        rect(&phases, r2_kids[0])[2],
        34.0,
        "tight flex 1 of 3 (largest remainder)"
    );
    assert_eq!(rect(&phases, r2_kids[1])[2], 10.0, "Lay::loose stays at 10");
    assert_eq!(
        rect(&phases, r2_kids[2])[2],
        10.0,
        "Node::loose stays at 10"
    );

    // Changing flex weight 1 -> 3 keeps identical 90w share: hints are NOT props,
    // so the leaf's Paint does NOT run (only parent Measure re-evaluates and cuts off).
    let before = phases.visits();
    phases
        .lease()
        .update(st, |s, marks| s.flex_weight.set(marks, 3));
    phases.frame(false, &mut delta);
    delta.reset();
    let v = phases.visits().since(before);
    assert_eq!(children(&phases, r0), r0_kids, "leaf kept");
    assert_eq!(v.lane(BUILD), 1, "root view rebuilt");
    assert_eq!(
        v.lane(PAINT),
        0,
        "hint change did not rebind leaf props or repaint"
    );
    assert_eq!(v.lane(MEASURE), 1, "only row parent re-measured");

    // Control: switching tight -> loose shrinks the leaf 90 -> 10, which runs Measure/Place/Paint.
    let before = phases.visits();
    phases
        .lease()
        .update(st, |s, marks| s.use_loose.set(marks, true));
    phases.frame(false, &mut delta);
    let v = phases.visits().since(before);
    assert_eq!(
        rect(&phases, r0_kids[0])[2],
        10.0,
        "loose flex shrinks to natural 10"
    );
    assert!(
        v.lane(PLACE) > 0 && v.lane(PAINT) > 0,
        "control: size change runs Place and Paint"
    );
}

/// Rows of a 10x40 box and one hinted child aligned to the row's end, so the
/// child's offset shows whether the alignment `data` set survived the flex
/// hint after it.
#[derive(PartialEq)]
struct MergeScreen;

impl Component for MergeScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let end = ParentData::align_self(AlignSelf::End);
        let tall = SizedBox::fixed(Size::new(10.0, 40.0));
        ui.column().show(|ui| {
            ui.sized(SizedBox::width(100.0)).show(|ui| {
                ui.row().show(|ui| {
                    ui.sized(tall).show(|ui| {
                        ui.add(BoxLeaf(1));
                    });
                    ui.add(BoxLeaf(2).data(end).flex(1));
                });
            });
            ui.sized(SizedBox::width(100.0)).show(|ui| {
                ui.row().show(|ui| {
                    ui.sized(tall).show(|ui| {
                        ui.add(BoxLeaf(3));
                    });
                    ui.add(BoxLeaf(4).data(end).loose(1));
                });
            });
            ui.sized(SizedBox::width(100.0)).show(|ui| {
                ui.row().show(|ui| {
                    ui.sized(tall).show(|ui| {
                        ui.add(BoxLeaf(5));
                    });
                    ui.column().data(end).flex(1).show(|ui| {
                        ui.add(BoxLeaf(6));
                    });
                });
            });
            ui.sized(SizedBox::width(100.0)).show(|ui| {
                ui.row().show(|ui| {
                    ui.sized(tall).show(|ui| {
                        ui.add(BoxLeaf(7));
                    });
                    ui.column().data(end).loose(1).show(|ui| {
                        ui.add(BoxLeaf(8));
                    });
                });
            });
            // `data` after `flex` replaces it: aligned, with no flex share.
            ui.sized(SizedBox::width(100.0)).show(|ui| {
                ui.row().show(|ui| {
                    ui.sized(tall).show(|ui| {
                        ui.add(BoxLeaf(9));
                    });
                    ui.add(BoxLeaf(10).flex(1).data(end));
                });
            });
        });
    }
}

#[test]
fn flex_and_loose_hints_keep_the_parent_data_set_before_them() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(400, 400, 1.0);
    let mut phases = unrooted.root(Root::new(MergeScreen));
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);

    let col = children(&phases, phases.root())[0];
    let hinted: Vec<[f32; 4]> = children(&phases, col)
        .into_iter()
        .map(|sized| {
            let row = children(&phases, sized)[0];
            rect(&phases, children(&phases, row)[1])
        })
        .collect();
    assert_eq!(
        hinted,
        [
            [10.0, 30.0, 90.0, 10.0],
            [10.0, 30.0, 10.0, 10.0],
            [10.0, 30.0, 90.0, 10.0],
            [10.0, 30.0, 10.0, 10.0],
            [10.0, 30.0, 10.0, 10.0],
        ],
        "Lay data().flex(), Lay data().loose(), Node data().flex(), Node data().loose() keep \
         the end alignment and take their share; flex().data() keeps only data's fields"
    );
}

kui_core::state! {
    struct ReadState {
        local_list: Local<Vec<u64>>,
        latest_val: Latest<u64>,
        shared_list: Shared<Vec<u64>>,
        memo_input: Local<u64>,
        memo_derived: Memo<u64>,
        #[cells(slots_at)]
        slots: [Local<u64>; 2],
        unrelated: Local<u64>,
    }
}

#[derive(PartialEq)]
struct ReadScreen {
    st: StateId<ReadState>,
    self_shared: ByPtr<Arc<Shared<Vec<u64>>>>,
    scroll: StateId<ScrollState>,
    builds: ByPtr<Arc<AtomicU64>>,
}

impl Component for ReadScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        self.builds.fetch_add(1, Ordering::Relaxed);
        // M4 lifetime proof: every returned reference borrows from the Build
        // reader / cell, NOT `&self`, so `ui.add` and nested `show` follow
        // freely while all references stay live!
        let st = ui.state(self.st);
        let local_items = ui.read(&st.local_list);
        let latest_n = ui.latest(&st.latest_val);
        let state_shared = ui.shared(&st.shared_list);
        let own_shared = ui.shared(&*self.self_shared);
        let derived = ui.memo(&st.memo_derived);
        let lens_items = ui.read(ui.field(ReadState::local_list(self.st)));
        let slot0 = *ui.read(ui.field_at(ReadState::slots_at(self.st, 0)));

        ui.column().show(|ui| {
            ui.add(BoxLeaf(latest_n + *derived + slot0));
            for &id in local_items {
                ui.add(BoxLeaf(id).key(id));
            }
            for &id in state_shared {
                ui.add(BoxLeaf(id).key(100 + id));
            }
            for &id in own_shared {
                ui.add(BoxLeaf(id).key(200 + id));
            }
            // Nested inside both `ui.scroll(..).show` and `ui.column().show`:
            // `rd` propagates so reads work everywhere.
            ui.scroll(self.scroll).show(|ui| {
                let again = ui.read(ui.field(ReadState::local_list(self.st)));
                ui.add(BoxLeaf(again.len() as u64));
            });
            ui.column().show(|ui| {
                let s0 = *ui.read(ui.field_at(ReadState::slots_at(self.st, 0)));
                ui.add(BoxLeaf(s0 + lens_items.len() as u64));
            });
        });
        // Keep all M4 borrows live past every `&mut ui` mutation above.
        assert_eq!(local_items.len(), lens_items.len());
        assert!(!state_shared.is_empty());
        assert!(!own_shared.is_empty());
        assert!(*derived > 0);
    }
}

#[test]
fn ui_read_helpers_return_reader_lifetime_and_track_edges() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(400, 400, 1.0);
    let (latest_cell, mut latest_tx): (Latest<u64>, LatestTx<u64>) =
        Latest::new(unrooted.lease().changes(), 1);
    let (shared_cell, mut shared_tx): (Shared<Vec<u64>>, SharedTx<Vec<u64>>) =
        Shared::new(unrooted.lease().changes(), vec![10]);
    let (own_cell, mut own_tx): (Shared<Vec<u64>>, SharedTx<Vec<u64>>) =
        Shared::new(unrooted.lease().changes(), vec![20]);
    let (st, scroll) = {
        let mut lease = unrooted.lease();
        let st = lease.insert_state(|cx| {
            let memo_input = cx.local(5_u64);
            let memo_derived =
                cx.memo(|rd, id: StateId<ReadState>| *rd.local(&rd.state(id).memo_input) * 2);
            ReadState {
                local_list: cx.local(vec![1, 2]),
                latest_val: latest_cell,
                shared_list: shared_cell,
                memo_input,
                memo_derived,
                slots: [cx.local(7_u64), cx.local(9_u64)],
                unrelated: cx.local(0_u64),
            }
        });
        let scroll = lease.insert_state(ScrollState::new);
        (st, scroll)
    };
    let builds = Arc::new(AtomicU64::new(0));
    let mut phases = unrooted.root(Root::new(ReadScreen {
        st,
        self_shared: ByPtr::new(Arc::new(own_cell)),
        scroll,
        builds: ByPtr::new(Arc::clone(&builds)),
    }));
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
    delta.reset();
    assert_eq!(builds.load(Ordering::Relaxed), 1);

    // Unrelated cell edit runs 0 builds (control).
    phases
        .lease()
        .update(st, |s, marks| s.unrelated.set(marks, 99));
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(
        builds.load(Ordering::Relaxed),
        1,
        "unrelated write runs 0 builds"
    );

    // Each tracked source re-runs Build exactly once.
    phases
        .lease()
        .update(st, |s, marks| s.local_list.set(marks, vec![1, 2, 3]));
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(builds.load(Ordering::Relaxed), 2, "Local tracked");

    latest_tx.store(2);
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(builds.load(Ordering::Relaxed), 3, "Latest tracked");

    shared_tx.publish(vec![10, 11]);
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(builds.load(Ordering::Relaxed), 4, "State Shared tracked");

    own_tx.publish(vec![20, 21]);
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(builds.load(Ordering::Relaxed), 5, "Self Shared tracked");

    phases
        .lease()
        .update(st, |s, marks| s.memo_input.set(marks, 6));
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(builds.load(Ordering::Relaxed), 6, "Memo tracked");

    phases
        .lease()
        .update(st, |s, marks| s.slots[0].set(marks, 8));
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(builds.load(Ordering::Relaxed), 7, "LensAt slot tracked");
}

#[derive(PartialEq)]
struct AppRootParent {
    st: StateId<ParentsState>,
    child_builds: ByPtr<Arc<AtomicU64>>,
}

impl Component for AppRootParent {
    fn view(&self, ui: &mut Ui<'_>) {
        let _ = *ui.read(&ui.state(self.st).tick);
        ui.add(NewChild {
            n: 1,
            builds: self.child_builds.share(),
        });
    }
}

#[derive(PartialEq)]
struct NewChild {
    n: u64,
    builds: ByPtr<Arc<AtomicU64>>,
}

impl Component for NewChild {
    fn view(&self, ui: &mut Ui<'_>) {
        self.builds.fetch_add(1, Ordering::Relaxed);
        ui.add(BoxLeaf(self.n));
    }
}

#[test]
fn component_view_skips_equal_child_in_app_root() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 100, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| ParentsState {
            tick: cx.local(0),
            scrollbar: cx.local(false),
        });
        (themes, st)
    };
    let child_builds = Arc::new(AtomicU64::new(0));
    let mut phases = unrooted.root(AppRoot::new(
        themes,
        AppRootParent {
            st,
            child_builds: ByPtr::new(Arc::clone(&child_builds)),
        },
    ));
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
    delta.reset();
    assert_eq!(child_builds.load(Ordering::Relaxed), 1);

    // Parent rebuilds with equal `NewChild` props -> `NewChild::view` skipped whole.
    phases
        .lease()
        .update(st, |s, marks| s.tick.edit(marks, |t| *t += 1));
    phases.frame(false, &mut delta);
    assert_eq!(
        child_builds.load(Ordering::Relaxed),
        1,
        "equal child skipped"
    );
}

#[test]
fn ui_new_carries_build_reader_by_construction() {
    struct ReaderBody {
        st: StateId<ParentsState>,
        seen: Arc<AtomicU64>,
    }
    impl Body for ReaderBody {
        fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            let ui = Ui::new(cx.kids(), rd, Look::BARE);
            let tick = *ui.read(&ui.state(self.st).tick);
            self.seen.store(tick, Ordering::Relaxed);
        }
    }
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let st = unrooted.lease().insert_state(|cx| ParentsState {
        tick: cx.local(42),
        scrollbar: cx.local(false),
    });
    let seen = Arc::new(AtomicU64::new(0));
    let mut phases = unrooted.root(ReaderBody {
        st,
        seen: Arc::clone(&seen),
    });
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
    assert_eq!(seen.load(Ordering::Relaxed), 42);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "was reached twice under one parent")]
fn node_show_duplicate_site_stops_debug_build() {
    fn one_col(ui: &mut Ui<'_>) {
        ui.column().show(|ui| {
            ui.add(BoxLeaf(1));
        });
    }
    #[derive(PartialEq)]
    struct Dup;
    impl Component for Dup {
        fn view(&self, ui: &mut Ui<'_>) {
            one_col(ui);
            one_col(ui);
        }
    }
    let mut phases = Phases::new(Config::default(), || {}, Root::new(Dup));
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "the key 7 was given twice at")]
fn lay_duplicate_explicit_key_stops_debug_build() {
    #[derive(PartialEq)]
    struct DupKey;
    impl Component for DupKey {
        fn view(&self, ui: &mut Ui<'_>) {
            for id in [7_u64, 7] {
                ui.add(BoxLeaf(id).key(id));
            }
        }
    }
    let mut phases = Phases::new(Config::default(), || {}, Root::new(DupKey));
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
}

#[test]
fn field_state_read_ui_tracks_field_edits_in_build() {
    kui_core::state! {
        struct FieldReadState {
            symbol: kui_widgets::FieldState,
        }
    }
    #[derive(PartialEq)]
    struct FieldReader {
        st: StateId<FieldReadState>,
        builds: ByPtr<Arc<AtomicU64>>,
        last_len: ByPtr<Arc<AtomicU64>>,
    }
    impl Component for FieldReader {
        fn view(&self, ui: &mut Ui<'_>) {
            self.builds.fetch_add(1, Ordering::Relaxed);
            let value = ui.state(self.st).symbol.read_ui(ui);
            self.last_len
                .store(value.text().len() as u64, Ordering::Relaxed);
            ui.add(BoxLeaf(value.text().len() as u64));
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let st = unrooted.lease().insert_state(|cx| FieldReadState {
        symbol: kui_widgets::FieldState::new(cx),
    });
    let builds = Arc::new(AtomicU64::new(0));
    let last_len = Arc::new(AtomicU64::new(u64::MAX));
    let mut phases = unrooted.root(Root::new(FieldReader {
        st,
        builds: ByPtr::new(Arc::clone(&builds)),
        last_len: ByPtr::new(Arc::clone(&last_len)),
    }));
    let mut delta = FrameDelta::with_capacity(DELTA);

    phases.frame(true, &mut delta);
    delta.reset();
    assert_eq!(builds.load(Ordering::Relaxed), 1);
    assert_eq!(last_len.load(Ordering::Relaxed), 0);

    // Idle frame: no rebuild.
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(builds.load(Ordering::Relaxed), 1);

    // Editing `symbol` invalidates the tracked `read_ui` Build dependency.
    phases.lease().update(st, |s, marks| {
        let _ = s.symbol.set_text(marks, "NVDA");
    });
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(builds.load(Ordering::Relaxed), 2);
    assert_eq!(last_len.load(Ordering::Relaxed), 4);
}
