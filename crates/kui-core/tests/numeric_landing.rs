//! Integration tests for Batch 5 `W1a` follow-up (`N1`–`N4`):
//! - `N1`: tracked numeric-table landing at `WindowText::begin_frame` so static
//!   `1x` numeric nodes re-measure and match a fresh window (`incremental == fresh`)
//!   without mid-frame `drain_numeric()` skew.
//! - `N2`/`N3`: unified core numeric routing directly inside `text::measure` and
//!   `PaintCx::text_str_with_width` (wide fits take `NumericFace` with 0 shapes;
//!   narrow boxes fall back to general shaping/ellipsis).
//! - `N4`: `MeasureCx::text_within` + `PaintCx::text_str_within` cache hit (`1`
//!   shape invocation) vs mismatched inset width (`2` shape invocations).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use kui_core::layout::{Align2, Constraints, Size};
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{
    BUILD, Body, Config, MEASURE, MeasureCx, PAINT, PLACE, PaintCx, Phases, PlaceCx, Rd,
    TextConfig, lane,
};
use kui_core::slots::At;
use kui_records::{DeltaFlags, FrameDelta, GlyphKeyBits, GlyphRec, Paint, SlotRef};
use kui_text::{
    DeclaredStyles, FontLibrary, FontSpec, GlyphKey, NumericStatus, StyleId, TextEngine,
    TextShaping, TextStyle,
};

fn fresh_plex_library() -> Arc<FontLibrary> {
    Arc::new(kui_text::testing::plex_sans())
}

fn seg_spec() -> MountSpec {
    MountSpec {
        reserve: RecordReserve::NONE.glyph_run(32),
        ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root: false,
        })
    }
}

struct SlotMap(BTreeMap<u32, (u8, GlyphKeyBits)>);

impl SlotMap {
    fn new() -> Self {
        Self(BTreeMap::new())
    }

    fn apply(&mut self, delta: &FrameDelta) {
        if delta.flags.contains(DeltaFlags::FULL) || delta.flags.contains(DeltaFlags::SLOTS_RESET) {
            self.0.clear();
        }
        for assign in delta.slot_assignments() {
            self.0
                .insert(assign.slot.index(), (assign.slot.generation(), assign.key));
        }
    }

    fn resolve(&self, slot: SlotRef) -> GlyphKey {
        let &(generation, bits) = self
            .0
            .get(&slot.index())
            .expect("slot must be assigned before segment write");
        assert_eq!(generation, slot.generation());
        GlyphKey::from_bits(bits.words()).expect("valid glyph key")
    }
}

type GlyphRecord = ([f32; 2], GlyphKey, u32);
type ReplayRun = (Vec<GlyphRecord>, [f32; 4], f32);

fn replay_glyphs(phases: &Phases, node: NodeId) -> ReplayRun {
    let mut delta = FrameDelta::new();
    phases.replay(&mut delta);
    let mut slots = SlotMap::new();
    slots.apply(&delta);
    let seg = delta
        .segments()
        .iter()
        .find(|s| s.id.index() == node.index())
        .expect("node segment");
    let runs = delta.runs_of(seg);
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    let glyphs = delta
        .run_records::<GlyphRec>(run)
        .expect("glyph records")
        .iter()
        .map(|g| (g.origin, slots.resolve(g.slot), g.flags()))
        .collect();
    (glyphs, run.bounds, run.pad)
}

/// Wait on a separate probe `TextEngine` over the same `FontLibrary` until the
/// background proof for `style` has published to the shared `NumericStore`,
/// without calling `drain_numeric()` on the window under test.
fn wait_until_library_proved(library: &Arc<FontLibrary>, style: &TextStyle) {
    let mut probe = TextEngine::new(library);
    let id = probe.style(style);
    probe.prewarm(&[FontSpec::of(style)]);
    kui_text::testing::wait_for_numeric_worker(
        library,
        || {
            probe.drain_numeric();
            probe.numeric(id).map(|_| ())
        },
        "numeric proof did not finish",
    );
}

struct StaticTextLeaf {
    text: &'static str,
    style: StyleId,
    measured_baseline: Option<f32>,
}

impl Body for StaticTextLeaf {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let ts = cx.text(self.text, self.style);
        if let Some(y) = ts.first_baseline {
            cx.set_baseline(y);
        }
        ts.size
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        self.measured_baseline = Some(cx.size().width);
        cx.text_str(
            [0.0, 0.0],
            self.text,
            self.style,
            Align2::LEFT_TOP,
            Paint::slot(1),
        );
    }
}

fn build_fresh_numeric_window(
    library: &Arc<FontLibrary>,
    numeric_ts: &TextStyle,
    text: &'static str,
) -> (Phases, NodeId) {
    let mut styles = DeclaredStyles::new();
    let num_style = styles.declare(numeric_ts);
    let mut fresh = Phases::new(
        Config {
            nodes: 16,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(library), styles)),
        || {},
        (),
    );
    fresh.set_viewport(600, 200, 1.0);
    let root = fresh.root();
    let node = fresh
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(),
            StaticTextLeaf {
                text,
                style: num_style,
                measured_baseline: None,
            },
        )
        .unwrap();
    let mut delta = FrameDelta::new();
    fresh.frame(true, &mut delta);
    (fresh, node)
}

/// `N1`: a static numeric leaf measured at `1x` before its `NumericFace` lands
/// uses the general shaper on Frame 1 (`W_shape`). Once the table lands, the
/// next frame (even with only a `PAINT` mark or no user marks at all) drains
/// the table at `WindowText::begin_frame`, re-measures and repaints the waiting
/// node once, and matches a fresh post-landing window bit-for-bit on rect,
/// glyphs, origins, and run bounds.
#[test]
fn one_x_numeric_landing_re_measures_and_matches_fresh_on_paint_only_frame() {
    let library = fresh_plex_library();
    let numeric_ts = TextStyle::default()
        .font_size(13.0)
        .max_lines(1)
        .shaping(TextShaping::Numeric);

    // Start with no numeric style declared so the proof is guaranteed not to
    // have started or landed before Frame 1 runs (zero timing race).
    let mut phases = Phases::new(
        Config {
            nodes: 16,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(&library), DeclaredStyles::new())),
        || {},
        (),
    );
    phases.set_viewport(600, 200, 1.0);
    let num_style = phases.text_mut().unwrap().style(&numeric_ts);
    assert!(
        phases.text().unwrap().numeric(num_style).is_none(),
        "table must not be landed before Frame 1"
    );

    let root = phases.root();
    let node = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(),
            StaticTextLeaf {
                text: "1,234,567.89",
                style: num_style,
                measured_baseline: None,
            },
        )
        .unwrap();

    // Frame 1: measured and painted via general shaper (unrounded 1x pitch).
    let mut delta = FrameDelta::new();
    let f1 = phases.frame(true, &mut delta);
    assert!(f1.shown);
    assert!(
        phases.text().unwrap().numeric(num_style).is_none(),
        "no table landed yet"
    );
    let rect_before = phases.rect(node).expect("measured before landing");
    assert_eq!(phases.recheck_paint(), []);

    // Now request the numeric proof and wait on a separate probe engine so
    // `phases` itself has NOT drained yet: `WindowText::begin_frame` must do
    // the drain and wake the waiting node!
    phases
        .text_mut()
        .unwrap()
        .prewarm(&[FontSpec::of(&numeric_ts)]);
    wait_until_library_proved(&library, &numeric_ts);
    assert!(
        phases.text().unwrap().numeric(num_style).is_none(),
        "phases has not drained until begin_frame"
    );

    // Trigger a Paint-only mark (simulating an ink/parent repaint right after
    // landing): `begin_frame` drains the table AND marks Measure + Paint so
    // the node re-measures to `W_table` before Paint runs.
    phases.lease().dirty(node, LaneBits::from_bits(1 << PAINT));
    let before_visits = phases.visits();
    delta.reset();
    let f2 = phases.frame(false, &mut delta);
    let v2 = phases.visits().since(before_visits);
    assert!(f2.shown);
    assert!(
        phases.text().unwrap().numeric(num_style).is_some(),
        "begin_frame drained the landed numeric table"
    );
    assert!(
        v2.lane(MEASURE) >= 1,
        "landing must trigger Measure on waiting node (got {v2:?})"
    );
    assert!(
        v2.lane(PAINT) >= 1,
        "late runtime prewarm landing must trigger Paint (got {v2:?})"
    );

    // The general shaper took the table's 1x digit pitch: the figure does
    // not move when its table lands. The re-measure above (Measure and
    // Paint lanes) is the positive control.
    let rect_after = phases.rect(node).expect("measured after landing");
    assert_eq!(
        rect_after, rect_before,
        "the 1x figure keeps its rect when its table lands"
    );
    assert_eq!(phases.recheck_paint(), []);

    // Build a fresh window with the table already landed and compare bit-for-bit.
    let (fresh, fresh_node) = build_fresh_numeric_window(&library, &numeric_ts, "1,234,567.89");

    assert_eq!(
        phases.rect(node),
        fresh.rect(fresh_node),
        "incremental rect after landing must equal fresh window"
    );
    assert_eq!(
        replay_glyphs(&phases, node),
        replay_glyphs(&fresh, fresh_node),
        "incremental glyph keys, origins, and bounds must equal fresh window"
    );

    // Subsequent idle frame runs zero lanes: waiter was cleared once landed.
    let v_idle_before = phases.visits();
    delta.reset();
    let f3 = phases.frame(false, &mut delta);
    let v3 = phases.visits().since(v_idle_before);
    assert!(!f3.shown);
    assert_eq!(
        [
            v3.lane(BUILD),
            v3.lane(MEASURE),
            v3.lane(PLACE),
            v3.lane(PAINT)
        ],
        [0, 0, 0, 0]
    );
}

/// Batch 35 `S2`: a run-time `prewarm` of a style whose face already has a
/// table makes the style Ready with no landing. A node measured in it on the
/// normal shaper must re-measure on the next frame (an idle window must ask
/// for that frame), and the window must then equal a fresh build of the
/// declared style.
#[test]
fn late_prewarm_of_a_proved_face_re_measures_without_a_landing() {
    let library = fresh_plex_library();
    let face_ts = TextStyle::default()
        .font_size(13.0)
        .max_lines(1)
        .shaping(TextShaping::Numeric);
    // The default family named outright: a different `FontSpec` (a spec keys
    // on family, weight, style and shaping, not size) that resolves to the
    // same face at the same weight, so to the same table key.
    let late_ts = TextStyle::default()
        .font_size(13.0)
        .font_family(kui_text::testing::PLEX_SANS_FAMILY)
        .max_lines(1)
        .shaping(TextShaping::Numeric);

    // The face's table, proved and landed in this window.
    let mut styles = DeclaredStyles::new();
    let face_style = styles.declare(&face_ts);
    let mut phases = Phases::new(
        Config {
            nodes: 16,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(&library), styles)),
        || {},
        (),
    );
    phases.set_viewport(600, 200, 1.0);
    wait_until_library_proved(&library, &face_ts);
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    assert!(
        phases.text().unwrap().numeric(face_style).is_some(),
        "the face's table landed"
    );

    // A numeric label in a style this window never declared: normal shaper.
    let late_style = phases.text_mut().unwrap().style(&late_ts);
    assert!(phases.text().unwrap().numeric(late_style).is_none());
    let root = phases.root();
    let node = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(),
            StaticTextLeaf {
                text: "1,234,567.89",
                style: late_style,
                measured_baseline: None,
            },
        )
        .unwrap();
    delta.reset();
    phases.frame(true, &mut delta);
    let rect_before = phases.rect(node).expect("measured on the normal shaper");
    assert!(!phases.wants_frame());

    // Run-time prewarm of the same face: Ready at once, with no landing.
    let landed_before = phases.text().unwrap().numeric_landed_count();
    phases
        .text_mut()
        .unwrap()
        .prewarm(&[FontSpec::of(&late_ts)]);
    assert!(
        phases.text().unwrap().numeric(late_style).is_some(),
        "the late style is Ready before any frame"
    );
    assert!(phases.wants_frame(), "a late prewarm asks for a frame");

    let before_visits = phases.visits();
    delta.reset();
    phases.frame(false, &mut delta);
    let visits = phases.visits().since(before_visits);
    assert_eq!(
        phases.text().unwrap().numeric_landed_count(),
        landed_before,
        "no table landed: the face's table was already here"
    );
    // Positive control: the node re-measured on its table; the shaper had
    // taken the table's 1x digit pitch, so its rect stays.
    assert!(
        visits.lane(MEASURE) >= 1 && visits.lane(PAINT) >= 1,
        "the late style re-measures and repaints its node (got {visits:?})"
    );
    let rect_after = phases.rect(node).expect("re-measured");
    assert_eq!(rect_after, rect_before, "the 1x figure keeps its rect");
    assert_eq!(phases.recheck_paint(), []);

    let (fresh, fresh_node) = build_fresh_numeric_window(&library, &late_ts, "1,234,567.89");
    assert_eq!(
        phases.rect(node),
        fresh.rect(fresh_node),
        "incremental rect after a late prewarm must equal a fresh window"
    );
    assert_eq!(
        replay_glyphs(&phases, node),
        replay_glyphs(&fresh, fresh_node),
        "incremental glyphs after a late prewarm must equal a fresh window"
    );

    // The next idle frame asks for nothing and runs nothing.
    assert!(!phases.wants_frame());
    let before = phases.visits();
    delta.reset();
    let idle = phases.frame(false, &mut delta);
    let visits = phases.visits().since(before);
    assert!(!idle.shown);
    assert_eq!([visits.lane(MEASURE), visits.lane(PAINT)], [0, 0]);
}

/// `N1`: unmounting a waiting numeric node before its table lands prunes it
/// cleanly without panicking or marking stale slots, and manually draining
/// while a live waiter remains sets `wants_frame() == true`.
#[test]
fn numeric_waiter_prunes_unmounted_and_signals_wants_frame_after_manual_drain() {
    let library = fresh_plex_library();
    let numeric_ts = TextStyle::default()
        .font_size(13.0)
        .max_lines(1)
        .shaping(TextShaping::Numeric);

    let mut phases = Phases::new(
        Config {
            nodes: 16,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(&library), DeclaredStyles::new())),
        || {},
        (),
    );
    phases.set_viewport(600, 200, 1.0);
    let num_style = phases.text_mut().unwrap().style(&numeric_ts);
    let root = phases.root();
    let gone = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(),
            StaticTextLeaf {
                text: "123.45",
                style: num_style,
                measured_baseline: None,
            },
        )
        .unwrap();
    let keeper = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(),
            StaticTextLeaf {
                text: "1,234,567.89",
                style: num_style,
                measured_baseline: None,
            },
        )
        .unwrap();

    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    let keeper_before = phases.rect(keeper).unwrap();
    phases.lease().unmount(gone).unwrap();
    delta.reset();
    phases.frame(false, &mut delta);
    assert!(!phases.wants_frame());

    // Request proof, wait, and drain manually on `phases.text_mut()`.
    phases
        .text_mut()
        .unwrap()
        .prewarm(&[FontSpec::of(&numeric_ts)]);
    wait_until_library_proved(&library, &numeric_ts);
    assert!(phases.text_mut().unwrap().drain_numeric());
    assert!(
        phases.wants_frame(),
        "landed table with live numeric waiter must report wants_frame() == true"
    );

    let before_visits = phases.visits();
    delta.reset();
    phases.frame(false, &mut delta);
    let visits = phases.visits().since(before_visits);
    // Positive control: the kept waiter re-measured on its table; the
    // pruned one is not visited. Its 1x rect stays: one digit pitch.
    assert!(
        visits.lane(MEASURE) >= 1,
        "the keeper re-measures (got {visits:?})"
    );
    assert_eq!(phases.rect(keeper).unwrap(), keeper_before);
    assert!(!phases.wants_frame());
    assert_eq!(phases.recheck_paint(), []);
}

struct MeasureOnlyNumericLeaf {
    text: &'static str,
    style: StyleId,
}

impl Body for MeasureOnlyNumericLeaf {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.text(self.text, self.style).size
    }
}

/// `N1`: a non-painting node that measures numeric text (e.g. `Token::Clear`
/// label) records its waiter during Measure and re-measures to `W_table` once
/// the table lands.
#[test]
fn measure_only_numeric_node_re_measures_on_landing() {
    let library = fresh_plex_library();
    let numeric_ts = TextStyle::default()
        .font_size(13.0)
        .max_lines(1)
        .shaping(TextShaping::Numeric);
    let mut phases = Phases::new(
        Config {
            nodes: 8,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(&library), DeclaredStyles::new())),
        || {},
        (),
    );
    phases.set_viewport(600, 200, 1.0);
    let num_style = phases.text_mut().unwrap().style(&numeric_ts);
    let root = phases.root();
    let node = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(3)),
            MeasureOnlyNumericLeaf {
                text: "1,234,567.89",
                style: num_style,
            },
        )
        .unwrap();

    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    let rect_before = phases.rect(node).unwrap();

    phases
        .text_mut()
        .unwrap()
        .prewarm(&[FontSpec::of(&numeric_ts)]);
    wait_until_library_proved(&library, &numeric_ts);
    let before_visits = phases.visits();
    delta.reset();
    phases.frame(false, &mut delta);
    let visits = phases.visits().since(before_visits);
    assert!(
        visits.lane(MEASURE) >= 1,
        "measure-only numeric node must re-measure on landing (got {visits:?})"
    );
    let rect_after = phases.rect(node).unwrap();
    assert_eq!(
        rect_after, rect_before,
        "on the table's 1x digit pitch: the same rect as the shaper's"
    );
}

struct InsetTextLeaf {
    text: &'static str,
    style: StyleId,
    measure_inset: f32,
    paint_inset: f32,
}

impl Body for InsetTextLeaf {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let max_w = (cx.constraints().max.width - self.measure_inset).max(0.0);
        cx.text_within(self.text, self.style, max_w).size
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let max_w = (cx.committed_max_width() - self.paint_inset).max(0.0);
        cx.text_str_within(
            [0.0, 0.0],
            self.text,
            self.style,
            max_w,
            Align2::LEFT_TOP,
            Paint::slot(1),
        );
    }
}

struct FixedBox(Size);

impl Body for FixedBox {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let child_c = Constraints::loose(self.0);
        let mut child = cx.first_child();
        while let Some(id) = child {
            cx.measure(id, child_c);
            child = cx.next_sibling(id);
        }
        self.0
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        while let Some(id) = child {
            cx.place(id, 0.0, 0.0);
            child = cx.next_sibling(id);
        }
    }
}

/// `N4`: `MeasureCx::text_within` paired with `PaintCx::text_str_within` at
/// the same inset produces exactly `1` shape invocation (`Paint` hits
/// `Measure`'s shape), while a mismatched inset width produces `2`.
#[test]
fn text_within_and_text_str_within_hit_one_shape_and_mismatch_shapes_twice() {
    let library = fresh_plex_library();
    let mut styles = DeclaredStyles::new();
    let ellipsis = styles.declare(&TextStyle::default().font_size(14.0).single_line());
    let sample = "Frame Rendering Latency Summary Beyond Box Width";

    // Matching inset (24 pt on both Measure and Paint): exactly 1 shape!
    {
        let mut phases = Phases::new(
            Config {
                nodes: 8,
                ..Config::default()
            }
            .with_text(TextConfig::new(Arc::clone(&library), styles.clone())),
            || {},
            (),
        );
        phases.set_viewport(320, 120, 2.0);
        let root = phases.root();
        let box_node = phases
            .lease()
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(2)),
                FixedBox(Size::new(140.0, 40.0)),
            )
            .unwrap();
        let leaf = phases
            .lease()
            .mount(
                Some(box_node),
                At::End,
                seg_spec(),
                InsetTextLeaf {
                    text: sample,
                    style: ellipsis,
                    measure_inset: 24.0,
                    paint_inset: 24.0,
                },
            )
            .unwrap();
        let before = phases.text().unwrap().shape_invocations();
        let mut delta = FrameDelta::new();
        phases.frame(true, &mut delta);
        assert_eq!(
            phases.text().unwrap().shape_invocations(),
            before + 1,
            "matching text_within / text_str_within inset must share 1 shape"
        );
        assert_eq!(phases.recheck_paint(), []);

        // Paint-only frame reuses the retained ShapeHandle with 0 new shapes.
        phases.lease().dirty(leaf, LaneBits::from_bits(1 << PAINT));
        delta.reset();
        phases.frame(false, &mut delta);
        assert_eq!(phases.text().unwrap().shape_invocations(), before + 1);
    }

    // Mismatched inset (24 pt in Measure vs 40 pt in Paint): 2 distinct shapes!
    {
        let mut phases = Phases::new(
            Config {
                nodes: 8,
                ..Config::default()
            }
            .with_text(TextConfig::new(library, styles)),
            || {},
            (),
        );
        phases.set_viewport(320, 120, 2.0);
        let root = phases.root();
        let box_node = phases
            .lease()
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(2)),
                FixedBox(Size::new(140.0, 40.0)),
            )
            .unwrap();
        phases
            .lease()
            .mount(
                Some(box_node),
                At::End,
                seg_spec(),
                InsetTextLeaf {
                    text: sample,
                    style: ellipsis,
                    measure_inset: 24.0,
                    paint_inset: 40.0,
                },
            )
            .unwrap();
        let before = phases.text().unwrap().shape_invocations();
        let mut delta = FrameDelta::new();
        phases.frame(true, &mut delta);
        assert_eq!(
            phases.text().unwrap().shape_invocations(),
            before + 2,
            "mismatched text_within / text_str_within widths must shape twice"
        );
    }
}

/// `N2`/`N3`: unified core `MeasureCx::text_within` + `PaintCx::text_str_within`
/// route eligible single-line numeric styles directly through `NumericFace`
/// (`0` shapes) when the figure fits, and fall back to general shaping when
/// constrained narrower than the figure.
#[test]
fn core_text_routes_numeric_zero_shapes_when_fitting_and_falls_back_when_narrow() {
    let library = fresh_plex_library();
    let numeric_ts = TextStyle::default().font_size(13.0).numeric().single_line();
    let mut styles = DeclaredStyles::new();
    let num_style = styles.declare(&numeric_ts);
    let mut phases = Phases::new(
        Config {
            nodes: 16,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(&library), styles)),
        || {},
        (),
    );
    phases.set_viewport(400, 160, 2.0);
    wait_until_library_proved(&library, &numeric_ts);
    assert!(phases.text_mut().unwrap().drain_numeric());

    let root = phases.root();
    let wide_box = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(2)),
            FixedBox(Size::new(200.0, 40.0)),
        )
        .unwrap();
    phases
        .lease()
        .mount(
            Some(wide_box),
            At::End,
            seg_spec(),
            InsetTextLeaf {
                text: "987,654.32",
                style: num_style,
                measure_inset: 16.0,
                paint_inset: 16.0,
            },
        )
        .unwrap();

    let shapes_before = phases.text().unwrap().shape_invocations();
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    assert_eq!(
        phases.text().unwrap().shape_invocations(),
        shapes_before,
        "fitting numeric text_within/text_str_within must invoke 0 shapes"
    );
    assert_eq!(phases.recheck_paint(), []);

    // Narrow box (36 pt total - 16 pt inset = 20 pt max): falls back to general shaper.
    let narrow_box = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(2)),
            FixedBox(Size::new(36.0, 40.0)),
        )
        .unwrap();
    let narrow_leaf = phases
        .lease()
        .mount(
            Some(narrow_box),
            At::End,
            seg_spec(),
            InsetTextLeaf {
                text: "987,654.32",
                style: num_style,
                measure_inset: 16.0,
                paint_inset: 16.0,
            },
        )
        .unwrap();
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        phases.text().unwrap().shape_invocations(),
        shapes_before + 1,
        "narrow numeric text_within/text_str_within must fall back to 1 shared shape"
    );
    assert!(phases.rect(narrow_leaf).unwrap()[2] <= 20.0);
    assert_eq!(phases.recheck_paint(), []);
}

/// Wait until `wakes` reaches at least `target`, panicking if `library`'s
/// numeric worker dies or never publishes (load-proof: batch 35).
fn wait_for_wake(library: &FontLibrary, wakes: &AtomicUsize, target: usize) {
    kui_text::testing::wait_for_numeric_worker(
        library,
        || (wakes.load(Ordering::Acquire) >= target).then_some(()),
        "window wake did not fire after numeric table publish",
    );
}

/// `W-R1`: primary startup flow where a numeric style is declared in
/// `DeclaredStyles` and its background proof finishes AFTER Frame 1 while the
/// window is idle. `Board::publish` invokes the window wake callback,
/// `Phases::wants_frame()` flips `false -> true` with NO manual `drain_numeric()`
/// and NO user dirty marks, and Frame 2 drains at `WindowText::begin_frame` and
/// re-measures ONLY the waiting numeric leaf (exact `MEASURE == 1`, NOT its
/// non-numeric sibling), matching a fresh post-landing window bit-for-bit.
#[test]
fn declared_numeric_landing_wakes_idle_window_without_manual_drain() {
    let library = fresh_plex_library();
    let barrier = Arc::new(Barrier::new(2));
    kui_text::testing::hold_numeric_proof(&library, Some(Arc::clone(&barrier)));

    let plain_ts = TextStyle::default().font_size(13.0).max_lines(1);
    let numeric_ts = plain_ts.shaping(TextShaping::Numeric);
    let mut styles = DeclaredStyles::new();
    let plain_style = styles.declare(&plain_ts);
    let num_style = styles.declare(&numeric_ts);

    let wakes = Arc::new(AtomicUsize::new(0));
    let wake_cb = {
        let wakes = Arc::clone(&wakes);
        move || {
            wakes.fetch_add(1, Ordering::Release);
        }
    };
    let mut phases = Phases::new(
        Config {
            nodes: 16,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(&library), styles)),
        wake_cb,
        (),
    );
    phases.set_viewport(600, 200, 1.0);

    let root = phases.root();
    let num_node = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(),
            StaticTextLeaf {
                text: "1,234,567.89",
                style: num_style,
                measured_baseline: None,
            },
        )
        .unwrap();
    let _plain_node = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(),
            StaticTextLeaf {
                text: "Static Label",
                style: plain_style,
                measured_baseline: None,
            },
        )
        .unwrap();

    // Frame 1: worker is held on `barrier`, so `num_style` is `Pending`.
    let mut delta = FrameDelta::new();
    let f1 = phases.frame(true, &mut delta);
    assert!(f1.shown);
    assert!(matches!(
        phases.text().unwrap().numeric_status(num_style),
        Some((_, NumericStatus::Pending))
    ));
    assert_eq!(phases.numeric_waiter_count(), 1);
    assert!(
        !phases.wants_frame(),
        "idle window waits quietly while pending"
    );
    let rect_before = phases.rect(num_node).unwrap();

    // Release the background proof worker without calling `drain_numeric()` or
    // dirtying any node: `Board::publish` wakes the window and `wants_frame()`
    // turns true automatically.
    wakes.store(0, Ordering::SeqCst);
    barrier.wait();
    kui_text::testing::hold_numeric_proof(&library, None);
    wait_for_wake(&library, &wakes, 1);

    assert!(
        phases.wants_frame(),
        "published numeric table must flip wants_frame() without manual drain"
    );

    // Frame 2: drains once in begin_frame and re-measures ONLY `num_node`
    // (root is a stack parent so root re-measures too; check leaf + root <= 2
    // and plain sibling never repaints -> PAINT == 1!).
    let before = phases.visits();
    delta.reset();
    let f2 = phases.frame(false, &mut delta);
    let v2 = phases.visits().since(before);
    assert!(f2.shown);
    assert!(matches!(
        phases.text().unwrap().numeric_status(num_style),
        Some((_, NumericStatus::Ready(_)))
    ));
    assert_eq!(
        v2.lane(PAINT),
        1,
        "only the waiting numeric leaf must repaint (not its plain sibling)"
    );
    assert!(v2.lane(MEASURE) >= 1 && v2.lane(MEASURE) <= 2);
    assert_eq!(phases.numeric_waiter_count(), 0);
    assert!(!phases.wants_frame());
    // The re-measure above (Measure lane) is the positive control: the 1x
    // figure keeps its rect, the shaper having taken the table's pitch.
    let rect_after = phases.rect(num_node).unwrap();
    assert_eq!(rect_after, rect_before);
    assert_eq!(phases.recheck_paint(), []);

    // Bit-for-bit parity with a fresh window.
    let (fresh, fresh_node) = build_fresh_numeric_window(&library, &numeric_ts, "1,234,567.89");
    assert_eq!(phases.rect(num_node), fresh.rect(fresh_node));
    assert_eq!(
        replay_glyphs(&phases, num_node),
        replay_glyphs(&fresh, fresh_node)
    );

    // Frame 3: completely idle.
    let v3_before = phases.visits();
    delta.reset();
    let f3 = phases.frame(false, &mut delta);
    let v3 = phases.visits().since(v3_before);
    assert!(!f3.shown);
    assert_eq!(
        [
            v3.lane(BUILD),
            v3.lane(MEASURE),
            v3.lane(PLACE),
            v3.lane(PAINT)
        ],
        [0, 0, 0, 0]
    );
}

/// `W-R2` + `W-R6`: `Unavailable` (undeclared) numeric styles record zero
/// waiters, unmounting waiting nodes immediately clears their waiter bits (even
/// when their slot is recycled for a new non-numeric node), and once all
/// waiters are unmounted a landing publication does not wake a wasted frame.
#[test]
fn unmount_and_unavailable_styles_keep_numeric_waiters_bounded() {
    let library = fresh_plex_library();
    let barrier = Arc::new(Barrier::new(2));
    kui_text::testing::hold_numeric_proof(&library, Some(Arc::clone(&barrier)));

    let plain_ts = TextStyle::default().font_size(13.0).max_lines(1);
    let declared_num_ts = plain_ts.shaping(TextShaping::Numeric);
    let undeclared_num_ts = TextStyle::default()
        .font_size(18.0)
        .weight(kui_text::FontWeight::Bold)
        .max_lines(1)
        .shaping(TextShaping::Numeric);

    let mut styles = DeclaredStyles::new();
    let plain_style = styles.declare(&plain_ts);
    let declared_num = styles.declare(&declared_num_ts);

    let wakes = Arc::new(AtomicUsize::new(0));
    let wake_cb = {
        let wakes = Arc::clone(&wakes);
        move || {
            wakes.fetch_add(1, Ordering::Release);
        }
    };
    let mut phases = Phases::new(
        Config {
            nodes: 16,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(&library), styles)),
        wake_cb,
        (),
    );
    phases.set_viewport(600, 200, 1.0);
    let undeclared_num = phases.text_mut().unwrap().style(&undeclared_num_ts);

    let root = phases.root();
    let w1 = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(),
            StaticTextLeaf {
                text: "100.00",
                style: declared_num,
                measured_baseline: None,
            },
        )
        .unwrap();
    let w2 = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(),
            StaticTextLeaf {
                text: "200.00",
                style: declared_num,
                measured_baseline: None,
            },
        )
        .unwrap();
    let _unavail = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(),
            StaticTextLeaf {
                text: "300.00",
                style: undeclared_num,
                measured_baseline: None,
            },
        )
        .unwrap();

    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    assert_eq!(
        phases.numeric_waiter_count(),
        2,
        "only Pending declared numeric nodes record waiters (Unavailable records 0)"
    );

    // Unmount w1 -> waiter count drops 2 -> 1 immediately; recycling its slot
    // with a non-numeric node keeps waiter count at 1.
    phases.lease().unmount(w1).unwrap();
    assert_eq!(phases.numeric_waiter_count(), 1);
    let _recycled = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(),
            StaticTextLeaf {
                text: "Recycled",
                style: plain_style,
                measured_baseline: None,
            },
        )
        .unwrap();
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(phases.numeric_waiter_count(), 1);

    // Unmount w2 -> waiter count drops to 0.
    phases.lease().unmount(w2).unwrap();
    assert_eq!(phases.numeric_waiter_count(), 0);
    delta.reset();
    phases.frame(false, &mut delta);
    assert!(!phases.wants_frame());

    // Release proof: with 0 live waiters, wants_frame() stays false and an idle
    // frame runs zero lanes.
    wakes.store(0, Ordering::SeqCst);
    barrier.wait();
    kui_text::testing::hold_numeric_proof(&library, None);
    wait_for_wake(&library, &wakes, 1);
    assert!(
        !phases.wants_frame(),
        "no live numeric waiters remain so wants_frame() stays false"
    );
    let before = phases.visits();
    delta.reset();
    let f = phases.frame(false, &mut delta);
    let v = phases.visits().since(before);
    assert!(!f.shown);
    assert_eq!(
        [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
        [0, 0, 0, 0]
    );
}

/// `W-R4`: `WindowText::maybe_numeric` handles `>= 64` declared styles via its
/// overflow bitmask and refreshes automatically at `begin_frame` when styles
/// are registered dynamically via `TextEngine::style`.
#[test]
fn style_mask_tracks_over_64_styles_and_runtime_registered_styles() {
    let library = fresh_plex_library();
    let mut declared = DeclaredStyles::new();
    let mut plain_ids = Vec::new();
    for i in 0..70_u16 {
        let id = declared.declare(&TextStyle::default().font_size(10.0 + f32::from(i) * 0.25));
        plain_ids.push(id);
    }
    let num_70 = declared.declare(&TextStyle::default().font_size(13.0).numeric().single_line());
    let plain_71 = declared.declare(&TextStyle::default().font_size(30.0));

    let mut phases = Phases::new(
        Config {
            nodes: 8,
            ..Config::default()
        }
        .with_text(TextConfig::new(library, declared)),
        || {},
        (),
    );
    phases.set_viewport(200, 100, 1.0);

    for (idx, &id) in plain_ids.iter().enumerate() {
        assert!(
            !phases.style_maybe_numeric(id),
            "declared plain style {idx} must be masked out"
        );
    }
    assert!(phases.style_maybe_numeric(num_70), "style 70 is numeric");
    assert!(
        !phases.style_maybe_numeric(plain_71),
        "style 71 (> 64) is non-numeric and masked out by high_numeric_mask"
    );

    // Dynamically register a non-numeric style and a numeric-eligible style at
    // runtime past index 64.
    let dyn_plain = phases
        .text_mut()
        .unwrap()
        .style(&TextStyle::default().font_size(31.0));
    let dyn_num = phases
        .text_mut()
        .unwrap()
        .style(&TextStyle::default().font_size(32.0).numeric().single_line());
    // Before begin_frame refreshes the mask, newly registered ids conservatively
    // pass maybe_numeric so no lookup ever misclassifies them.
    assert!(phases.style_maybe_numeric(dyn_plain));
    assert!(phases.style_maybe_numeric(dyn_num));

    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    assert!(
        !phases.style_maybe_numeric(dyn_plain),
        "begin_frame must refresh high_numeric_mask for runtime non-numeric styles"
    );
    assert!(
        phases.style_maybe_numeric(dyn_num),
        "begin_frame keeps runtime numeric-eligible styles enabled"
    );
}

/// A parent that dry-queries its numeric child, counting its measures.
struct DryProbeParent {
    measures: Arc<AtomicUsize>,
}

impl Body for DryProbeParent {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.measures.fetch_add(1, Ordering::Release);
        let child = cx.first_child().expect("numeric child");
        let dry = cx.size_of(child, Constraints::loose(Size::new(600.0, 200.0)));
        Size::new(dry.width + 10.0, dry.height)
    }
}

/// `W-R5`: a parent that only dry-queries (`MeasureCx::size_of`) a numeric
/// child while its table is `Pending` still re-measures once the table lands
/// because the child records its waiter bit on dry queries and `dirty_all`
/// walks `dry_used` up to the parent.
#[test]
fn dry_only_numeric_child_re_measures_parent_on_landing() {
    let library = fresh_plex_library();
    let barrier = Arc::new(Barrier::new(2));
    kui_text::testing::hold_numeric_proof(&library, Some(Arc::clone(&barrier)));

    let numeric_ts = TextStyle::default().font_size(13.0).numeric().single_line();
    let mut styles = DeclaredStyles::new();
    let num_style = styles.declare(&numeric_ts);

    let wakes = Arc::new(AtomicUsize::new(0));
    let wake_cb = {
        let wakes = Arc::clone(&wakes);
        move || {
            wakes.fetch_add(1, Ordering::Release);
        }
    };
    let mut phases = Phases::new(
        Config {
            nodes: 16,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(&library), styles.clone())),
        wake_cb,
        (),
    );
    phases.set_viewport(600, 200, 1.0);
    let measures = Arc::new(AtomicUsize::new(0));
    let root = phases.root();
    let parent = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(4)),
            DryProbeParent {
                measures: Arc::clone(&measures),
            },
        )
        .unwrap();
    let _child = phases
        .lease()
        .mount(
            Some(parent),
            At::End,
            MountSpec::new(NodeKind::new(3)),
            MeasureOnlyNumericLeaf {
                text: "1,234,567.89",
                style: num_style,
            },
        )
        .unwrap();

    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    let parent_before = phases.rect(parent).unwrap();
    assert_eq!(phases.numeric_waiter_count(), 1);
    assert!(!phases.wants_frame());

    wakes.store(0, Ordering::SeqCst);
    barrier.wait();
    kui_text::testing::hold_numeric_proof(&library, None);
    wait_for_wake(&library, &wakes, 1);
    assert!(phases.wants_frame());

    let parent_measures = measures.load(Ordering::Acquire);
    delta.reset();
    phases.frame(false, &mut delta);
    assert!(
        measures.load(Ordering::Acquire) > parent_measures,
        "dry-querying parent must re-measure on landing"
    );
    let parent_after = phases.rect(parent).unwrap();
    assert_eq!(
        parent_after, parent_before,
        "on the table's 1x digit pitch: the parent keeps its rect"
    );
    assert_eq!(phases.numeric_waiter_count(), 0);
    assert!(!phases.wants_frame());

    // Parity with fresh window.
    let mut fresh = Phases::new(
        Config {
            nodes: 16,
            ..Config::default()
        }
        .with_text(TextConfig::new(library, styles)),
        || {},
        (),
    );
    fresh.set_viewport(600, 200, 1.0);
    let froot = fresh.root();
    let fparent = fresh
        .lease()
        .mount(
            Some(froot),
            At::End,
            MountSpec::new(NodeKind::new(4)),
            DryProbeParent {
                measures: Arc::new(AtomicUsize::new(0)),
            },
        )
        .unwrap();
    fresh
        .lease()
        .mount(
            Some(fparent),
            At::End,
            MountSpec::new(NodeKind::new(3)),
            MeasureOnlyNumericLeaf {
                text: "1,234,567.89",
                style: num_style,
            },
        )
        .unwrap();
    delta.reset();
    fresh.frame(true, &mut delta);
    assert_eq!(phases.rect(parent), fresh.rect(fparent));
}

/// `W-R6`: a numeric string longer than `MAX_NUM_BYTES` (48 bytes) falls back
/// cleanly to the general shaper with exact Measure/Paint parity and no panic.
#[test]
fn numeric_string_over_max_num_bytes_falls_back_cleanly() {
    let long_num = "12345678901234567890123456789012345678901234567890123456";
    assert!(long_num.len() > kui_core::numeric::MAX_NUM_BYTES);

    let library = fresh_plex_library();
    let numeric_ts = TextStyle::default().font_size(13.0).numeric().single_line();
    let mut styles = DeclaredStyles::new();
    let num_style = styles.declare(&numeric_ts);
    let mut phases = Phases::new(
        Config {
            nodes: 16,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(&library), styles)),
        || {},
        (),
    );
    phases.set_viewport(1200, 160, 2.0);
    wait_until_library_proved(&library, &numeric_ts);
    assert!(phases.text_mut().unwrap().drain_numeric());

    let root = phases.root();
    let node = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec {
                reserve: RecordReserve::NONE.glyph_run(64),
                ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
                    overlay: false,
                    root: false,
                })
            },
            StaticTextLeaf {
                text: long_num,
                style: num_style,
                measured_baseline: None,
            },
        )
        .unwrap();

    let shapes_before = phases.text().unwrap().shape_invocations();
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    assert_eq!(
        phases.text().unwrap().shape_invocations(),
        shapes_before + 1,
        "text longer than MAX_NUM_BYTES must fall back to 1 shared general shape"
    );
    assert_eq!(phases.recheck_paint(), []);
    let (glyphs, _, _) = replay_glyphs(&phases, node);
    assert_eq!(glyphs.len(), long_num.len());
}
