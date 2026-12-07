//! `Clip` and `Surface::clipped`: each writes one `RowKind::Clip`
//! row its descendants hang from, at mount and in the frame its box
//! changes; a box with no area hides what it holds; a clip lays out what it
//! holds as it was given; a clipped surface clips inside its rim, on whole
//! device pixels, and follows a feel with another rim; a toggle remounts;
//! an unclipped surface is unchanged. And the overflow counter as widgets
//! see it: a child past a clip still counts, a scroll frame at fractional
//! scales counts nothing.

use std::cell::Cell;
use std::sync::{Arc, OnceLock};

use kui_core::cells::Local;
use kui_core::layout::{Size, SizedBox, snap_up};
use kui_core::node::NodeId;
use kui_core::phase::{Config, Marks, Phases, StateId, TextConfig};
use kui_core::visits::OverflowSite;
use kui_records::{DeltaCapacity, FrameDelta, PropId, QuadRec, RowIndex, RowKind, RowLocal};
use kui_text::{DeclaredStyles, FontLibrary};
use kui_widgets::feel::{Finish, Part, Recipe};
use kui_widgets::{
    ClipBody, ClippedSurfaceBody, Component, Elevation, Feel, FeelId, ScrollState, SurfaceBody,
    Theme, Themes, Ui, chassis_clip_box, chassis_inset,
};

const THEME: Theme = kui_widgets::probe::THEME;

/// The probe's raised recipe with a rim three points thick.
static THICK_RAISED: Recipe = Recipe {
    border_w: 3.0,
    ..*kui_widgets::probe::FEEL.recipe(Part::Raised, Finish::Neutral)
};
static THICK: Feel = kui_widgets::probe::FEEL
    .derive("clip thick")
    .part(Part::Raised, &THICK_RAISED);

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 128,
    edits: 64,
    ids: 128,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

/// What the screen holds in its box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Clip,
    Surface,
    Clipped,
    Scroll,
}

kui_core::state! {
    struct Model {
        width: Local<f32>,
        height: Local<f32>,
        mode: Local<Mode>,
        /// An inflexible row wider than the box inside.
        wide: Local<bool>,
    }
}

thread_local! {
    /// The node the screen holds (the clip, the surface or the scroll).
    static HELD: Cell<Option<NodeId>> = const { Cell::new(None) };
    /// The clip inside it.
    static INNER: Cell<Option<NodeId>> = const { Cell::new(None) };
    /// The row inside that.
    static ROW: Cell<Option<NodeId>> = const { Cell::new(None) };
}

#[derive(PartialEq)]
struct Screen {
    st: StateId<Model>,
    scroll: StateId<ScrollState>,
}

/// An inner clip holding, when `wide`, a row of two 80-point boxes.
fn inner(ui: &mut Ui<'_>, wide: bool) {
    let inner = ui.build().clip().show(|ui| {
        if wide {
            let row = ui.build().row().show(|ui| {
                ui.build()
                    .sized(SizedBox::fixed(Size::new(80.0, 10.0)))
                    .show(|_| {});
                ui.build()
                    .sized(SizedBox::fixed(Size::new(80.0, 10.0)))
                    .show(|_| {});
            });
            ROW.set(row);
        }
    });
    INNER.set(inner);
}

impl Component for Screen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let model = ui.state(self.st);
        let size = Size::new(*ui.read(&model.width), *ui.read(&model.height));
        let mode = *ui.read(&model.mode);
        let wide = *ui.read(&model.wide);
        let scroll = self.scroll;
        ui.build().sized(SizedBox::fixed(size)).show(|ui| {
            let held = match mode {
                Mode::Clip => ui.build().clip().show(|ui| inner(ui, wide)),
                Mode::Surface => ui
                    .build()
                    .surface(Elevation::Raised)
                    .show(|ui| inner(ui, wide)),
                Mode::Clipped => ui
                    .build()
                    .surface(Elevation::Raised)
                    .clipped()
                    .show(|ui| inner(ui, wide)),
                Mode::Scroll => ui
                    .build()
                    .scroll(scroll)
                    .vertical()
                    .chassis(Elevation::Bay)
                    .show(|ui| {
                        // Width so the content has area: a box with none is
                        // never counted.
                        ui.build()
                            .sized(SizedBox::fixed(Size::new(40.0, 2_000.0)))
                            .show(|_| {});
                    }),
            };
            HELD.set(held);
        });
    }
}

/// A window holding one [`Screen`].
struct Rig {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Model>,
    themes: Themes,
}

impl Rig {
    /// A window `px` device pixels square at `scale`, holding `mode` in a
    /// box of `size` points.
    fn new(px: u32, scale: f32, mode: Mode, size: Size) -> Self {
        let config = Config {
            nodes: 64,
            rows: 64,
            ..Config::default()
        }
        .with_text(TextConfig::new(library(), DeclaredStyles::new()));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(px, px, scale);
        let (st, themes, scroll) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install(&mut lease);
            let scroll = lease.insert_state(ScrollState::new);
            let st = lease.insert_state(|cx| Model {
                width: cx.local(size.width),
                height: cx.local(size.height),
                mode: cx.local(mode),
                wide: cx.local(false),
            });
            (st, themes, scroll)
        };
        let phases = unrooted.root(themes.root(Screen { st, scroll }));
        let mut rig = Self {
            phases,
            delta: FrameDelta::with_capacity(CAP),
            st,
            themes,
        };
        rig.frame();
        rig
    }

    /// One frame; the overflows it counted.
    fn frame(&mut self) -> u64 {
        self.delta.reset();
        let before = self.phases.visits();
        self.phases.frame(false, &mut self.delta);
        self.phases.visits().since(before).overflows()
    }

    fn update(&mut self, change: impl FnOnce(&mut Model, &mut Marks)) {
        let st = self.st;
        self.phases.lease().update(st, change);
    }

    fn held(&self) -> NodeId {
        HELD.get().expect("the screen holds a node")
    }

    /// Row `k` of `node`.
    fn row(&self, node: NodeId, k: usize) -> PropId {
        let node = self.phases.nodes().node(node).expect("mounted");
        node.rows().get(k).expect("the row")
    }

    fn origin_row(&self, node: NodeId) -> Option<RowIndex> {
        let node = self.phases.nodes().node(node).expect("mounted");
        node.origin_row()
            .and_then(|row| RowIndex::new(row.index()).ok())
    }

    /// The write of `row` in the last frame.
    fn written(&self, row: PropId) -> Option<RowLocal> {
        self.delta
            .rows()
            .iter()
            .find(|write| write.id == row)
            .map(|write| write.row)
    }

    fn rect(&self, node: NodeId) -> [f32; 4] {
        self.phases.rect(node).expect("a mounted node")
    }
}

fn index(row: PropId) -> Option<RowIndex> {
    RowIndex::new(row.index()).ok()
}

/// A clip writes its row at mount, under its origin row, with its box; a
/// resize writes the new box in that frame; a box with no area hides what
/// it holds; a frame with nothing changed writes nothing.
#[test]
fn a_clip_writes_its_row_at_mount_and_on_a_resize_in_that_frame() {
    let mut rig = Rig::new(400, 1.0, Mode::Clip, Size::new(120.0, 80.0));
    let clip = rig.held();
    assert!(rig.phases.body::<ClipBody>(clip).is_some());
    let row = rig.row(clip, 0);
    // The mount frame ran in `Rig::new`, and its delta is still the rig's.
    let written = rig.written(row).expect("written in the mount frame");
    assert_eq!(written.kind, RowKind::Clip as u32);
    assert_eq!(written.params, [0.0, 0.0, 120.0, 80.0]);
    assert_eq!(written.opacity, 1.0);
    assert_eq!(
        written.parent(),
        rig.origin_row(clip),
        "under its origin row"
    );
    // A full pass writes it again, the same.
    rig.delta.reset();
    rig.phases.frame(true, &mut rig.delta);
    assert_eq!(rig.written(row), Some(written), "written on a full pass");

    assert_eq!(rig.frame(), 0);
    assert_eq!(rig.written(row), None, "nothing changed, nothing written");

    rig.update(|m, marks| {
        m.width.set(marks, 90.0);
    });
    rig.frame();
    let written = rig.written(row).expect("written in the resize's frame");
    assert_eq!(written.params, [0.0, 0.0, 90.0, 80.0]);

    rig.update(|m, marks| {
        m.width.set(marks, 0.0);
    });
    rig.frame();
    let written = rig
        .written(row)
        .expect("written in the frame it lost its area");
    assert_eq!(written.params, [0.0; 4]);
    assert_eq!(written.opacity, 0.0, "no area: what it holds is hidden");
}

/// A clip lays out what it holds under the constraints it was given, not
/// loosened: a child under a tight box fills it.
#[test]
fn a_clip_measures_what_it_holds_as_it_was_given() {
    let rig = Rig::new(400, 1.0, Mode::Clip, Size::new(120.0, 80.0));
    let inner = INNER.get().expect("the inner clip");
    assert_eq!(rig.rect(inner)[2..], [120.0, 80.0]);
}

/// A child past a clip still counts: what it cuts did not fit. The row is
/// named.
#[test]
fn a_child_past_a_clip_still_counts() {
    let mut rig = Rig::new(400, 1.0, Mode::Clip, Size::new(100.0, 40.0));
    rig.update(|m, marks| {
        m.wide.set(marks, true);
    });
    assert_eq!(rig.frame(), 1, "the second box ends at 160 of 100");
    let last = rig.phases.last_overflow().expect("named");
    assert_eq!(last.site, OverflowSite::Place);
    assert_eq!(Some(last.node), ROW.get());
    rig.update(|m, marks| {
        m.width.set(marks, 200.0);
    });
    assert_eq!(rig.frame(), 0, "both fit in 200");
}

/// A clipped surface clips inside its rim: its box is the surface inset by
/// the chassis's inset rounded up to whole device pixels, at each scale.
/// Its chassis is its own, drawn with its origin row; what it holds hangs
/// from the clip row.
#[test]
fn a_clipped_surface_clips_inside_its_rim_at_each_scale() {
    let raised = kui_widgets::probe::FEEL.recipe(Part::Raised, Finish::Neutral);
    for scale in [1.0_f32, 1.25, 1.5] {
        let mut rig = Rig::new(600, scale, Mode::Clipped, Size::new(160.0, 96.0));
        let surface = rig.held();
        assert!(rig.phases.body::<ClippedSurfaceBody>(surface).is_some());
        let size = Size::new(rig.rect(surface)[2], rig.rect(surface)[3]);
        let clip = rig.row(surface, 0);
        rig.delta.reset();
        rig.phases.frame(true, &mut rig.delta);
        let written = rig.written(clip).expect("written");
        let inset = snap_up(chassis_inset(raised), scale);
        assert!(
            (inset * scale - (inset * scale).round()).abs() < 1.0e-3,
            "whole pixels at {scale}"
        );
        assert!(
            (inset * scale).round() >= chassis_inset(raised) * scale - 1.0e-3,
            "it still clears the rim at {scale}"
        );
        let due = [inset, inset, size.width - inset, size.height - inset];
        assert_eq!(written.params, due, "at {scale}");
        assert_eq!(written.params, chassis_clip_box(raised, size, scale));
        assert_eq!(written.parent(), rig.origin_row(surface));
        // The chassis is drawn by the surface itself.
        let segment = rig
            .delta
            .segments()
            .iter()
            .find(|s| s.id.index() == surface.index())
            .expect("the surface's segment");
        let quads: usize = rig
            .delta
            .runs_of(segment)
            .iter()
            .filter_map(|run| rig.delta.run_records::<QuadRec>(run))
            .map(<[QuadRec]>::len)
            .sum();
        assert!(quads > 0, "its chassis");
        // What it holds hangs from its clip row.
        let inner = INNER.get().expect("the inner clip");
        let node = rig.phases.nodes().node(inner).expect("mounted");
        let origin = node.origin_row().expect("a root's origin row");
        let hung = rig.written(origin).expect("written on a full pass");
        assert_eq!(hung.parent(), index(clip));
    }
}

/// A clipped surface writes its clip row in the mount frame and in the
/// frame it is resized; one narrower than twice its inset clips at its
/// middle, a box with no area, and hides what it holds.
#[test]
fn a_clipped_surface_follows_a_resize_and_hides_what_it_holds_when_too_small() {
    let raised = kui_widgets::probe::FEEL.recipe(Part::Raised, Finish::Neutral);
    let inset = snap_up(chassis_inset(raised), 1.0);
    assert!(inset > 0.0, "the probe's raised chassis has a rim");
    let mut rig = Rig::new(400, 1.0, Mode::Clipped, Size::new(160.0, 96.0));
    let surface = rig.held();
    let clip = rig.row(surface, 0);
    let written = rig.written(clip).expect("written in the mount frame");
    assert_eq!(written.params, [inset, inset, 160.0 - inset, 96.0 - inset]);

    rig.update(|m, marks| {
        m.width.set(marks, 120.0);
    });
    rig.frame();
    let written = rig.written(clip).expect("written in the resize's frame");
    assert_eq!(written.params, [inset, inset, 120.0 - inset, 96.0 - inset]);
    assert_eq!(written.opacity, 1.0);

    let narrow = inset;
    rig.update(|m, marks| {
        m.width.set(marks, narrow);
    });
    rig.frame();
    assert_eq!(rig.rect(surface)[2], narrow, "the box it was given");
    let half = 0.5 * narrow;
    assert_eq!(
        chassis_clip_box(raised, Size::new(narrow, 96.0), 1.0),
        [half, inset, half, 96.0 - inset],
        "clamped at its middle"
    );
    let written = rig
        .written(clip)
        .expect("written in the frame it lost its area");
    assert_eq!(written.params, [0.0; 4]);
    assert_eq!(written.opacity, 0.0, "no area: what it holds is hidden");
}

/// A feel with a thicker rim moves the clip box in the frame it is set,
/// with the surface's size unchanged.
#[test]
fn a_feel_with_another_rim_moves_the_clip_box() {
    let mut rig = Rig::new(400, 1.0, Mode::Clipped, Size::new(160.0, 96.0));
    let surface = rig.held();
    let clip = rig.row(surface, 0);
    {
        let mut lease = rig.phases.lease();
        let thick: FeelId = rig.themes.add_feel(&mut lease, &THICK);
        assert!(rig.themes.set_feel(&mut lease, thick));
    }
    rig.frame();
    let written = rig.written(clip).expect("written in the switch's frame");
    let probe = kui_widgets::probe::FEEL.recipe(Part::Raised, Finish::Neutral);
    let inset = snap_up(chassis_inset(&THICK_RAISED), 1.0);
    assert!(inset > snap_up(chassis_inset(probe), 1.0), "a thicker rim");
    assert_eq!(written.params, [inset, inset, 160.0 - inset, 96.0 - inset]);
    assert_eq!(rig.rect(surface)[2..], [160.0, 96.0], "the same size");
}

/// Turning a surface clipped and back remounts it with the other body,
/// with no refusal (a debug build stops at one); an unclipped surface's
/// body stays zero-sized and it stays a plain node with no rows.
#[test]
fn a_toggle_remounts_and_an_unclipped_surface_is_unchanged() {
    assert_eq!(size_of::<SurfaceBody>(), 0);
    let mut rig = Rig::new(400, 1.0, Mode::Surface, Size::new(160.0, 96.0));
    let plain = rig.held();
    assert!(rig.phases.body::<SurfaceBody>(plain).is_some());
    let node = rig.phases.nodes().node(plain).expect("mounted");
    assert_eq!(node.rows().len(), 0);
    assert_eq!(node.child_row(), None);

    rig.update(|m, marks| {
        m.mode.set(marks, Mode::Clipped);
    });
    rig.frame();
    let clipped = rig.held();
    assert_ne!(clipped, plain, "mounted again");
    assert!(rig.phases.body::<ClippedSurfaceBody>(clipped).is_some());
    let node = rig.phases.nodes().node(clipped).expect("mounted");
    assert_eq!(node.child_row(), Some(rig.row(clipped, 0)));
    let raised = kui_widgets::probe::FEEL.recipe(Part::Raised, Finish::Neutral);
    let written = rig
        .written(rig.row(clipped, 0))
        .expect("its clip row, written in the remount frame");
    assert_eq!(
        written.params,
        chassis_clip_box(raised, Size::new(160.0, 96.0), 1.0)
    );

    rig.update(|m, marks| {
        m.mode.set(marks, Mode::Surface);
    });
    rig.frame();
    assert!(rig.phases.body::<SurfaceBody>(rig.held()).is_some());
}

/// A scroll frame with a chassis, at fractional scales and odd pixel
/// sizes, counts nothing: its port and bar sit inside it, and its content,
/// taller than the port, is what it scrolls to.
#[test]
fn a_scroll_frame_counts_nothing_at_fractional_scales() {
    for scale in [1.25_f32, 1.75] {
        for (width, height) in [(161.0, 97.0), (157.3, 101.9)] {
            let mut rig = Rig::new(600, scale, Mode::Scroll, Size::new(width, height));
            assert_eq!(
                rig.phases.visits().overflows(),
                0,
                "{width}x{height} at {scale}"
            );
            rig.update(|m, marks| {
                m.width.set(marks, width - 13.0);
            });
            assert_eq!(rig.frame(), 0, "resized at {scale}");
        }
    }
}
