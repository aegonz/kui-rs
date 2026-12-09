//! Core paint text verbs (`PaintCx::text`, `PaintCx::text_str`), `LocalSlots`,
//! run bounds against real rastered ink, alignment, cutoff, groups, `recheck`,
//! and the F-398 scale-change contract (`scale 2 -> 1 -> 2`).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use kui_core::cells::Local;
use kui_core::layout::{Align2, Constraints, Flex, Size};
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{
    Body, Config, MeasureCx, PAINT, PaintCx, Phases, PlaceCx, Rd, StateId, TextConfig, lane,
};
use kui_core::slots::At;
use kui_records::{
    AA_PAD_PX, DeltaCapacity, DeltaFlags, FrameDelta, GlyphKeyBits, GlyphRec, KindId, Paint, Run,
    SNAP_PAD_PX, SlotRef, flags,
};
use kui_text::{
    DeclaredStyles, FontLibrary, GlyphKey, GlyphRasterizer, RasterImage, StyleId, TextOverflow,
    TextShaping, TextStyle,
};

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 256,
    edits: 128,
    ids: 256,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

const WRAP: usize = 0;
const SINGLE: usize = 1;
const ELLIPSIS: usize = 2;
const NUMERIC: usize = 3;
const ITALIC: usize = 4;
const TIGHT: usize = 5;
const TWO_LINES: usize = 6;

fn declared_styles() -> (DeclaredStyles, Vec<StyleId>) {
    let base = TextStyle::default().font_size(14.0);
    let mut declared = DeclaredStyles::new();
    let ids = [
        base,
        base.max_lines(1).overflow(TextOverflow::Visible),
        base.single_line().overflow(TextOverflow::Ellipsis),
        base.max_lines(1)
            .overflow(TextOverflow::Visible)
            .shaping(TextShaping::Numeric),
        base.italic(),
        base.line_height(0.8),
        base.max_lines(2).overflow(TextOverflow::Visible),
    ]
    .iter()
    .map(|style| declared.declare(style))
    .collect::<Vec<_>>();
    (declared, ids)
}

fn text_config() -> (Config, Vec<StyleId>) {
    let (styles, ids) = declared_styles();
    let cfg = Config {
        nodes: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), styles));
    (cfg, ids)
}

fn seg_spec(root: bool) -> MountSpec {
    MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
        overlay: false,
        root,
    })
}

kui_core::state! {
    struct LabelState {
        text: Local<String>,
        offset: Local<[f32; 2]>,
    }
}

struct TextLeaf {
    st: Option<StateId<LabelState>>,
    static_text: String,
    style: StyleId,
    at: [f32; 2],
    align: Align2,
    paint: Paint,
    use_args: bool,
    second: Option<String>,
    group_text: Option<String>,
    fixed_size: Option<Size>,
    measure_text: bool,
    /// Paint through `text_str_unbounded`.
    unbounded: bool,
}

impl TextLeaf {
    fn new(text: &str, style: StyleId) -> Self {
        Self {
            st: None,
            static_text: text.to_owned(),
            style,
            at: [0.0, 0.0],
            align: Align2::LEFT_TOP,
            paint: Paint::slot(1),
            use_args: false,
            second: None,
            group_text: None,
            fixed_size: None,
            measure_text: true,
            unbounded: false,
        }
    }
}

impl Body for TextLeaf {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let text = match self.st {
            Some(st) => rd.local(&rd.state(st).text).as_str(),
            None => self.static_text.as_str(),
        };
        if let Some(fixed) = self.fixed_size {
            if self.measure_text {
                let _ = cx.text(text, self.style);
            }
            return cx.constraints().constrain(fixed);
        }
        if self.measure_text {
            cx.text(text, self.style).size
        } else {
            cx.constraints().constrain(Size::new(100.0, 20.0))
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let text = match self.st {
            Some(st) => rd.local(&rd.state(st).text).as_str(),
            None => self.static_text.as_str(),
        };
        if self.unbounded {
            cx.text_str_unbounded(self.at, text, self.style, self.align, self.paint);
        } else if self.use_args {
            cx.text(
                self.at,
                format_args!("{text}"),
                self.style,
                self.align,
                self.paint,
            );
        } else {
            cx.text_str(self.at, text, self.style, self.align, self.paint);
        }
        if let Some(group_text) = &self.group_text {
            let row = cx.row(0).expect("group leaf owns a row");
            let style = self.style;
            let align = self.align;
            let paint = self.paint;
            cx.group(row, |cx| {
                cx.text_str([2.0, 3.0], group_text, style, align, paint);
            });
        }
        if let Some(second) = &self.second {
            cx.text_str(
                [self.at[0], self.at[1] + 20.0],
                second,
                self.style,
                self.align,
                self.paint,
            );
        }
    }
}

struct OffsetBox {
    st: StateId<LabelState>,
    child_width: f32,
}

impl Body for OffsetBox {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let child_c = Constraints::loose(Size::new(self.child_width, cx.constraints().max.height));
        if let Some(child) = cx.first_child() {
            cx.measure(child, child_c);
        }
        cx.constraints().max
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let [x, y] = *rd.local(&rd.state(self.st).offset);
        if let Some(child) = cx.first_child() {
            cx.place(child, x, y);
        }
    }
}

struct MeasureFirstOnly {
    width: f32,
}

impl Body for MeasureFirstOnly {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(first) = cx.first_child() {
            cx.measure(
                first,
                Constraints::loose(Size::new(self.width, cx.constraints().max.height)),
            );
        }
        cx.constraints().max
    }
}

struct FixedWidthColumn {
    width: f32,
}

impl Body for FixedWidthColumn {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let child_c = Constraints::loose(Size::new(self.width, f32::INFINITY));
        let mut h = 0.0_f32;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            h += cx.measure(child, child_c).height;
        }
        cx.constraints().constrain(Size::new(self.width, h))
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut y = 0.0_f32;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            cx.place(child, 0.0, y);
            y += cx.child_size(child).height;
        }
    }
}

#[derive(Default)]
struct SlotTracker {
    slots: BTreeMap<u32, (u8, GlyphKeyBits)>,
}

impl SlotTracker {
    fn apply(&mut self, delta: &FrameDelta) {
        if delta.flags.resets_slots() {
            self.slots.clear();
        }
        for assign in delta.slot_assignments() {
            self.slots
                .insert(assign.slot.index(), (assign.slot.generation(), assign.key));
        }
    }

    fn resolve(&self, slot: SlotRef) -> Option<GlyphKey> {
        let &(generation, bits) = self.slots.get(&slot.index())?;
        (generation == slot.generation() && generation != 0)
            .then(|| GlyphKey::from_bits(bits.words()).expect("valid key"))
    }
}

fn segment_glyphs(
    delta: &FrameDelta,
    node: NodeId,
) -> Option<(Vec<kui_records::Run>, Vec<GlyphRec>)> {
    let write = delta
        .segments()
        .iter()
        .find(|seg| seg.id.index() == node.index())?;
    let runs = delta.runs_of(write).to_vec();
    let mut glyphs = Vec::new();
    for run in &runs {
        if let Some(slice) = delta.run_records::<GlyphRec>(run) {
            glyphs.extend_from_slice(slice);
        }
    }
    Some((runs, glyphs))
}

#[test]
fn text_and_text_str_emit_identical_snapped_glyphs_cutoff_and_numeric_diff() {
    let (cfg, styles) = text_config();
    let mut phases = Phases::new(cfg, || {}, Flex::column());
    phases.set_viewport(400, 200, 1.0);
    let root = phases.root();
    let st = phases.lease().insert_state(|cx| LabelState {
        text: cx.local("1.23".to_owned()),
        offset: cx.local([0.0, 0.0]),
    });
    let mut leaf_str = TextLeaf::new("1.23", styles[NUMERIC]);
    leaf_str.st = Some(st);
    let mut leaf_args = TextLeaf::new("1.23", styles[NUMERIC]);
    leaf_args.st = Some(st);
    leaf_args.use_args = true;
    let n_str = phases
        .lease()
        .mount(Some(root), At::End, seg_spec(false), leaf_str)
        .unwrap();
    let n_args = phases
        .lease()
        .mount(Some(root), At::End, seg_spec(false), leaf_args)
        .unwrap();

    let mut delta = FrameDelta::with_capacity(CAP);
    let mut tracker = SlotTracker::default();
    phases.frame(true, &mut delta);
    tracker.apply(&delta);

    let (runs_a, glyphs_a) = segment_glyphs(&delta, n_str).expect("text_str segment");
    let (runs_b, glyphs_b) = segment_glyphs(&delta, n_args).expect("text args segment");
    assert_eq!(runs_a.len(), 1);
    assert_eq!(runs_b.len(), 1);
    assert_eq!(runs_a[0].kind, KindId::Glyph);
    assert_eq!(runs_a[0].pad, AA_PAD_PX + SNAP_PAD_PX);
    assert_eq!(runs_a[0].count, 4);
    // Plain text (no colour face) draws on the plain glyph pipeline.
    for runs in [&runs_a, &runs_b] {
        assert_ne!(runs[0].flags & Run::SLIM, 0, "a plain text run is slim");
    }
    assert_eq!(glyphs_a.len(), 4);
    assert_eq!(glyphs_b.len(), 4);
    // Same text, style, and slots (only y base differs by leaf height).
    for (ga, gb) in glyphs_a.iter().zip(&glyphs_b) {
        assert_eq!(ga.slot, gb.slot);
        assert_eq!(ga.flags() & flags::SNAP, flags::SNAP);
        assert_eq!(gb.flags() & flags::SNAP, flags::SNAP);
        assert!(tracker.resolve(ga.slot).is_some());
    }
    // Distinct digits ('1', '.', '2', '3') get distinct slots.
    let slots_123: Vec<SlotRef> = glyphs_a.iter().map(|g| g.slot).collect();
    for i in 0..slots_123.len() {
        for j in (i + 1)..slots_123.len() {
            assert_ne!(slots_123[i], slots_123[j]);
        }
    }

    // Equal re-record is cut off: 0 segment writes, 0 slot assignments.
    phases.lease().dirty(n_str, LaneBits::from_bits(1 << PAINT));
    delta.reset();
    let frame = phases.frame(false, &mut delta);
    assert!(!frame.shown);
    assert!(delta.is_empty());

    // Tabular digits: "1.23" -> "1.24" keeps identical size & advances, but
    // writes both segments because '4' gets a distinct slot!
    let size_before = phases.rect(n_str).unwrap();
    phases
        .lease()
        .update(st, |s, m| s.text.set(m, "1.24".to_owned()));
    delta.reset();
    let frame = phases.frame(false, &mut delta);
    tracker.apply(&delta);
    assert!(frame.shown);
    assert_eq!(
        phases.rect(n_str).unwrap(),
        size_before,
        "tabular advance equal"
    );
    assert_eq!(
        delta.slot_assignments().len(),
        1,
        "only digit '4' is newly assigned"
    );
    let (_, glyphs_124) = segment_glyphs(&delta, n_str).expect("1.24 wrote segment");
    assert_eq!(
        glyphs_124[0..3].iter().map(|g| g.slot).collect::<Vec<_>>(),
        slots_123[0..3]
    );
    assert_ne!(glyphs_124[3].slot, slots_123[3]);
    assert_eq!(phases.recheck_paint(), []);

    // Recheck does not mutate LocalSlots or queue assignments.
    let assigned_before = phases.slot_stats().unwrap().assigned;
    assert_eq!(phases.recheck_paint(), []);
    assert_eq!(phases.slot_stats().unwrap().assigned, assigned_before);
    assert!(!phases.wants_frame());

    // Replay matches live slot table and segments.
    let mut replay = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay);
    assert!(replay.flags.contains(DeltaFlags::FULL));
    let mut replayed_tracker = SlotTracker::default();
    replayed_tracker.apply(&replay);
    assert_eq!(replayed_tracker.slots, tracker.slots);
    // The replay keeps each run's class.
    for node in [n_str, n_args] {
        let (runs, _) = segment_glyphs(&replay, node).expect("a replayed segment");
        assert_eq!(runs.len(), 1);
        assert_ne!(runs[0].flags & Run::SLIM, 0, "a replayed plain run is slim");
    }
}

/// Text with a glyph from a colour face (Apple Color Emoji, by fallback
/// from IBM Plex Sans) may raster RGBA: its run is full, for the colour
/// glyph pipeline, also after a FULL replay; plain text beside it stays
/// slim.
#[cfg(target_os = "macos")]
#[test]
fn a_run_with_a_colour_face_is_full_and_plain_text_slim() {
    let library = Arc::new(
        FontLibrary::builder()
            .system_fonts(kui_text::SystemFonts::Curated)
            .app_family("Apple Color Emoji")
            .font_data(kui_text::testing::PLEX_SANS)
            .default_family(kui_text::testing::PLEX_SANS_FAMILY)
            .build(),
    );
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(&TextStyle::default().font_size(14.0));
    let cfg = Config {
        nodes: 8,
        ..Config::default()
    }
    .with_text(TextConfig::new(library, styles));
    let mut phases = Phases::new(cfg, || {}, Flex::column());
    phases.set_viewport(400, 200, 2.0);
    let root = phases.root();
    let emoji = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(false),
            TextLeaf::new("a\u{1F600}b", style),
        )
        .unwrap();
    let plain = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(false),
            TextLeaf::new("ab", style),
        )
        .unwrap();
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let mut replay = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay);
    assert!(replay.flags.contains(DeltaFlags::FULL));
    for (what, delta) in [("recorded", &delta), ("replayed", &replay)] {
        let (runs, glyphs) = segment_glyphs(delta, emoji).expect("the emoji segment");
        assert_eq!((runs.len(), glyphs.len()), (1, 3), "{what}");
        assert_eq!(
            runs[0].flags & Run::SLIM,
            0,
            "{what}: a colour face's run is full"
        );
        let (runs, _) = segment_glyphs(delta, plain).expect("the plain segment");
        assert_ne!(runs[0].flags & Run::SLIM, 0, "{what}: plain text is slim");
    }
}

#[test]
fn alignment_anchors_on_whole_device_pixels_including_negative_and_odd_parity() {
    let (cfg, styles) = text_config();
    let mut phases = Phases::new(cfg, || {}, Flex::column());
    phases.set_viewport(400, 400, 1.0);
    let root = phases.root();

    let alignments = [
        Align2::LEFT_TOP,
        Align2::CENTER_TOP,
        Align2::RIGHT_TOP,
        Align2::LEFT_CENTER,
        Align2::CENTER_CENTER,
        Align2::RIGHT_CENTER,
        Align2::LEFT_BOTTOM,
        Align2::CENTER_BOTTOM,
        Align2::RIGHT_BOTTOM,
    ];
    let mut nodes = Vec::new();
    for align in alignments {
        let mut leaf = TextLeaf::new("Box", styles[SINGLE]);
        leaf.at = [50.0, 20.0];
        leaf.align = align;
        leaf.fixed_size = Some(Size::new(100.0, 40.0));
        nodes.push(
            phases
                .lease()
                .mount(Some(root), At::End, seg_spec(true), leaf)
                .unwrap(),
        );
    }

    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let shaped = phases
        .text_mut()
        .unwrap()
        .shape("Box", styles[SINGLE], Some(100), 1.0)
        .unwrap()
        .clone();
    let w = shaped.size().width;
    let h = shaped.size().height;
    let (_, [gx0, gy0]) = shaped.displayed_runs()[0].located().next().unwrap();

    for (align, node) in alignments.into_iter().zip(nodes) {
        let (_, glyphs) = segment_glyphs(&delta, node).expect("aligned node painted");
        let want_x = (50.0 - align.horizontal.to_factor() * w + 0.5).floor() as i32 + gx0;
        let want_y = (20.0 - align.vertical.to_factor() * h + 0.5).floor() as i32 + gy0;
        assert_eq!(
            glyphs[0].origin,
            [want_x as f32, want_y as f32],
            "{align:?}"
        );
    }

    // Negative origin translation invariance: shifting `at` by -30 px shifts
    // every glyph origin by exactly -30 px (no truncation-toward-zero skew).
    let mut pos = TextLeaf::new("Box", styles[SINGLE]);
    pos.at = [10.0, 10.0];
    let mut neg = TextLeaf::new("Box", styles[SINGLE]);
    neg.at = [-20.0, -20.0];
    let n_pos = phases
        .lease()
        .mount(Some(root), At::End, seg_spec(true), pos)
        .unwrap();
    let n_neg = phases
        .lease()
        .mount(Some(root), At::End, seg_spec(true), neg)
        .unwrap();
    delta.reset();
    phases.frame(false, &mut delta);
    let (_, g_pos) = segment_glyphs(&delta, n_pos).unwrap();
    let (_, g_neg) = segment_glyphs(&delta, n_neg).unwrap();
    for (p, n) in g_pos.iter().zip(&g_neg) {
        assert_eq!(p.slot, n.slot, "same glyph keys across sign change");
        assert_eq!(p.origin[0] - n.origin[0], 30.0);
        assert_eq!(p.origin[1] - n.origin[1], 30.0);
    }
}

#[test]
fn moved_root_does_not_rerecord_and_moved_nonroot_keeps_slots_and_grid() {
    let (cfg, styles) = text_config();
    let mut phases = Phases::new(cfg, || {}, ());
    phases.set_viewport(600, 400, 1.5);
    let root = phases.root();
    let st_root = phases.lease().insert_state(|cx| LabelState {
        text: cx.local("RootText".to_owned()),
        offset: cx.local([10.0, 12.0]),
    });
    let st_nonroot = phases.lease().insert_state(|cx| LabelState {
        text: cx.local("ChildText".to_owned()),
        offset: cx.local([10.3, 12.7]),
    });
    let box_root = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(2)),
            OffsetBox {
                st: st_root,
                child_width: 200.0,
            },
        )
        .unwrap();
    let seg_root_leaf = phases
        .lease()
        .mount(
            Some(box_root),
            At::End,
            seg_spec(true),
            TextLeaf::new("RootText", styles[SINGLE]),
        )
        .unwrap();
    let box_nonroot = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(2)),
            OffsetBox {
                st: st_nonroot,
                child_width: 200.0,
            },
        )
        .unwrap();
    let nonroot_leaf = phases
        .lease()
        .mount(
            Some(box_nonroot),
            At::End,
            seg_spec(false),
            TextLeaf::new("ChildText", styles[SINGLE]),
        )
        .unwrap();

    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let (_, before_nonroot) = segment_glyphs(&delta, nonroot_leaf).unwrap();
    let slots_before: Vec<SlotRef> = before_nonroot.iter().map(|g| g.slot).collect();
    // Every origin sits on whole device pixels at scale 1.5.
    for g in &before_nonroot {
        let px = g.origin[0] * 1.5;
        let py = g.origin[1] * 1.5;
        assert!((px - px.round()).abs() < 1e-4, "x on grid: {px}");
        assert!((py - py.round()).abs() < 1e-4, "y on grid: {py}");
    }

    // Move segment root: only its origin row updates; segment is NOT re-recorded.
    phases
        .lease()
        .update(st_root, |s, m| s.offset.set(m, [42.0, 28.0]));
    delta.reset();
    phases.frame(false, &mut delta);
    assert!(
        segment_glyphs(&delta, seg_root_leaf).is_none(),
        "moved segment root must not re-record text"
    );
    assert!(!delta.rows().is_empty(), "origin row updated");

    // Move non-root: re-records with exact same SlotRefs (subpixel bins fixed!).
    phases
        .lease()
        .update(st_nonroot, |s, m| s.offset.set(m, [40.3, 32.7]));
    delta.reset();
    phases.frame(false, &mut delta);
    let (_, after_nonroot) = segment_glyphs(&delta, nonroot_leaf).expect("non-root repainted");
    let slots_after: Vec<SlotRef> = after_nonroot.iter().map(|g| g.slot).collect();
    assert_eq!(
        slots_after, slots_before,
        "moving a non-root keeps every glyph slot"
    );
    assert!(delta.slot_assignments().is_empty(), "no new slots on move");
    assert_eq!(phases.recheck_paint(), []);
}

#[test]
fn group_splits_glyph_runs_and_consecutive_text_merges_with_unioned_bounds() {
    let (cfg, styles) = text_config();
    let mut phases = Phases::new(cfg, || {}, Flex::column());
    phases.set_viewport(400, 200, 1.0);
    let root = phases.root();

    // Leaf 1: text + group(row) text + text => 3 runs in [origin, own, origin].
    let mut grouped = TextLeaf::new("Before", styles[SINGLE]);
    grouped.group_text = Some("Inside".to_owned());
    grouped.second = Some("After".to_owned());
    let spec_grouped = MountSpec {
        rows: 1,
        reserve: RecordReserve::NONE.glyph_run(6).glyph_run(6).glyph_run(5),
        ..seg_spec(true)
    };
    let n_grouped = phases
        .lease()
        .mount(Some(root), At::End, spec_grouped, grouped)
        .unwrap();

    // Leaf 2: two consecutive texts in same row => 1 merged run with unioned bounds.
    let mut merged = TextLeaf::new("First", styles[SINGLE]);
    merged.second = Some("Second".to_owned());
    let n_merged = phases
        .lease()
        .mount(Some(root), At::End, seg_spec(true), merged)
        .unwrap();

    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let own_row = phases
        .nodes()
        .node(n_grouped)
        .unwrap()
        .rows()
        .get(0)
        .unwrap()
        .index();
    let (runs_g, _) = segment_glyphs(&delta, n_grouped).unwrap();
    assert_eq!(runs_g.len(), 3, "text + group text + text => 3 runs");
    assert_ne!(runs_g[0].row, own_row);
    assert_eq!(runs_g[1].row, own_row);
    assert_eq!(runs_g[2].row, runs_g[0].row);
    assert_eq!(
        (runs_g[0].count, runs_g[1].count, runs_g[2].count),
        (6, 6, 5)
    );

    let (runs_m, _) = segment_glyphs(&delta, n_merged).unwrap();
    assert_eq!(
        runs_m.len(),
        1,
        "consecutive text in one row merges into 1 run"
    );
    assert_eq!(runs_m[0].count, 11);
    assert!(
        runs_m[0].bounds[3] > 20.0,
        "unioned bounds span second line at y+20"
    );
    assert_eq!(phases.recheck_paint(), []);
}

#[test]
fn bounds_hold_every_rastered_ink_pixel_and_unmeasured_draws_nothing() {
    let (cfg, styles) = text_config();
    let mut phases = Phases::new(cfg, || {}, MeasureFirstOnly { width: 90.0 });
    phases.set_viewport(400, 300, 1.0);
    let root = phases.root();

    let mut ink_leaf = TextLeaf::new("ÅÉÎõü gjpqy |}{ Ǻ one two three four", styles[TIGHT]);
    ink_leaf.second = Some("Italic Wg@&% Ǻ".to_owned());
    let measured_node = phases
        .lease()
        .mount(Some(root), At::End, seg_spec(true), ink_leaf)
        .unwrap();
    let unmeasured_node = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(true),
            TextLeaf::new("Hidden", styles[SINGLE]),
        )
        .unwrap();

    let mut delta = FrameDelta::with_capacity(CAP);
    let mut tracker = SlotTracker::default();
    phases.frame(true, &mut delta);
    tracker.apply(&delta);

    assert!(
        segment_glyphs(&delta, unmeasured_node).is_none(),
        "unmeasured node draws no text"
    );
    let (runs, glyphs) = segment_glyphs(&delta, measured_node).expect("measured node draws");
    assert_eq!(runs.len(), 1);
    let bounds = runs[0].bounds;
    assert_eq!(runs[0].pad, AA_PAD_PX + SNAP_PAD_PX);

    // Rasterize every emitted glyph with GlyphRasterizer and verify its inked
    // pixels lie strictly inside `runs[0].bounds`!
    let mut raster = GlyphRasterizer::new();
    let mut img = RasterImage::new();
    let mut faces = library().raster_faces();
    let mut inked_glyphs = 0usize;
    for g in &glyphs {
        let key = tracker.resolve(g.slot).expect("slot resolves");
        if !faces
            .rasterize(key, &mut raster, &mut img)
            .expect("face opens")
        {
            continue;
        }
        let ([bx, by], [w, h]) = (img.offset(), img.size().map(|v| v as i32));
        if w == 0 || h == 0 {
            continue;
        }
        inked_glyphs += 1;
        let left = g.origin[0] + bx as f32;
        let top = g.origin[1] + by as f32;
        let right = left + w as f32;
        let bottom = top + h as f32;
        assert!(
            left >= bounds[0] && top >= bounds[1] && right <= bounds[2] && bottom <= bounds[3],
            "glyph box [{left}, {top}, {right}, {bottom}] escapes run bounds {bounds:?}"
        );
    }
    assert!(
        inked_glyphs >= 20,
        "anchor: checked {inked_glyphs} inked glyphs"
    );
}

#[test]
fn empty_blank_clipped_and_italic_text_paint_cleanly() {
    let (cfg, styles) = text_config();
    let mut phases = Phases::new(cfg, || {}, FixedWidthColumn { width: 60.0 });
    phases.set_viewport(400, 300, 1.0);
    let root = phases.root();
    let n_empty = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(true),
            TextLeaf::new("", styles[SINGLE]),
        )
        .unwrap();
    let n_blank = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(true),
            TextLeaf::new("   ", styles[SINGLE]),
        )
        .unwrap();
    let n_clip = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(true),
            TextLeaf::new("one two three four five six seven eight", styles[TWO_LINES]),
        )
        .unwrap();
    let n_italic = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(true),
            TextLeaf::new("Italic Ǻ", styles[ITALIC]),
        )
        .unwrap();
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    assert!(segment_glyphs(&delta, n_empty).is_none());
    assert!(segment_glyphs(&delta, n_blank).is_none());
    let (_, g_clip) = segment_glyphs(&delta, n_clip).unwrap();
    let shaped_clip = phases
        .text_mut()
        .unwrap()
        .shape(
            "one two three four five six seven eight",
            styles[TWO_LINES],
            Some(60),
            1.0,
        )
        .unwrap();
    let displayed_count: usize = shaped_clip
        .displayed_runs()
        .iter()
        .map(|r| r.located().len())
        .sum();
    assert!(
        shaped_clip.glyph_runs().len() > 2,
        "anchor: wrapped past 2 lines"
    );
    assert_eq!(g_clip.len(), displayed_count, "only displayed_runs emitted");
    assert!(segment_glyphs(&delta, n_italic).is_some());
    assert_eq!(phases.recheck_paint(), []);
}

/// `text_str_unbounded` draws a text whole past a box narrower than it,
/// every glyph of its unbounded shape, where `text_str` in the same
/// ellipsizing style cuts it (the control). A wrapping style (`max_lines(0)`)
/// draws on one line, where `text_str` wraps it (the control); a
/// right-aligned anchor at the box's right edge draws it whole to the left,
/// past the box's left edge. An empty text draws nothing.
#[test]
fn text_str_unbounded_draws_whole_past_a_narrow_box() {
    let (cfg, styles) = text_config();
    let mut phases = Phases::new(cfg, || {}, FixedWidthColumn { width: 40.0 });
    phases.set_viewport(400, 300, 1.0);
    let root = phases.root();
    let text = "Diskqueuedepth";
    let mut mount = |leaf: TextLeaf| {
        phases
            .lease()
            .mount(Some(root), At::End, seg_spec(true), leaf)
            .unwrap()
    };
    let n_whole = mount(TextLeaf {
        unbounded: true,
        ..TextLeaf::new(text, styles[ELLIPSIS])
    });
    let n_cut = mount(TextLeaf::new(text, styles[ELLIPSIS]));
    let n_empty = mount(TextLeaf {
        unbounded: true,
        ..TextLeaf::new("", styles[ELLIPSIS])
    });
    let words = "Disk queue depth";
    let n_line = mount(TextLeaf {
        unbounded: true,
        ..TextLeaf::new(words, styles[WRAP])
    });
    let n_wrapped = mount(TextLeaf::new(words, styles[WRAP]));
    let n_right = mount(TextLeaf {
        unbounded: true,
        at: [40.0, 0.0],
        align: Align2::RIGHT_TOP,
        ..TextLeaf::new(text, styles[ELLIPSIS])
    });
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let all: usize = phases
        .text_mut()
        .unwrap()
        .shape(text, styles[ELLIPSIS], None, 1.0)
        .unwrap()
        .displayed_runs()
        .iter()
        .map(|r| r.located().len())
        .sum();
    assert_eq!(all, text.len(), "one glyph a letter");
    let (_, whole) = segment_glyphs(&delta, n_whole).unwrap();
    let (_, cut) = segment_glyphs(&delta, n_cut).unwrap();
    assert_eq!(whole.len(), all, "every glyph, past the 40 pt box");
    assert!(cut.len() < all, "the control: text_str cuts it");
    assert!(segment_glyphs(&delta, n_empty).is_none());

    let baselines = |node| {
        let (_, glyphs) = segment_glyphs(&delta, node).unwrap();
        let mut ys: Vec<u32> = glyphs.iter().map(|g| g.origin[1].to_bits()).collect();
        ys.dedup();
        (glyphs.len(), ys.len())
    };
    let letters = words.chars().filter(|c| !c.is_whitespace()).count();
    let (line_glyphs, line_ys) = baselines(n_line);
    assert!(line_glyphs >= letters, "every letter of {words:?}");
    assert_eq!(line_ys, 1, "a wrapping style draws on one line, unbounded");
    assert!(
        baselines(n_wrapped).1 > 1,
        "the control: text_str wraps it in the 40 pt box"
    );

    let (runs, right) = segment_glyphs(&delta, n_right).unwrap();
    assert_eq!(right.len(), all, "every glyph, right-aligned");
    let [left, _, ink_right, _] = runs[0].bounds;
    assert!(left < 0.0, "drawn past the box's left edge: {left}");
    assert!(
        ink_right <= 40.0 && ink_right > 30.0,
        "ends at the right anchor: {ink_right}"
    );
    assert_eq!(phases.recheck_paint(), []);
}

#[test]
fn relayout_all_resets_slots_and_repaints_glyph_nodes() {
    let (cfg, styles) = text_config();
    let mut phases = Phases::new(cfg, || {}, Flex::column());
    phases.set_viewport(400, 200, 1.0);
    let root = phases.root();
    let leaf = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(true),
            TextLeaf::new("Hello", styles[SINGLE]),
        )
        .unwrap();
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    assert_eq!(phases.slot_stats().unwrap().resets, 0);

    phases.relayout_all();
    delta.reset();
    phases.frame(false, &mut delta);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    assert_eq!(phases.slot_stats().unwrap().resets, 1);
    let (_, glyphs) = segment_glyphs(&delta, leaf).expect("repainted after relayout_all");
    assert!(glyphs.iter().all(|g| g.slot.generation() == 2));
    assert_eq!(phases.recheck_paint(), []);
}

fn foreign_style_id() -> StyleId {
    let mut other = DeclaredStyles::new();
    (0..64)
        .map(|k| other.declare(&TextStyle::default().font_size(8.0 + k as f32)))
        .last()
        .expect("foreign style")
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "no text engine")]
fn textless_window_panics_in_debug() {
    let mut phases = Phases::new(Config::default(), || {}, Flex::column());
    phases.set_viewport(200, 100, 1.0);
    let root = phases.root();
    let mut leaf = TextLeaf::new("hello", foreign_style_id());
    leaf.measure_text = false;
    phases
        .lease()
        .mount(Some(root), At::End, seg_spec(true), leaf)
        .unwrap();
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
}

#[cfg(not(debug_assertions))]
#[test]
fn textless_window_counts_and_draws_nothing_in_release() {
    let mut phases = Phases::new(Config::default(), || {}, Flex::column());
    phases.set_viewport(200, 100, 1.0);
    let root = phases.root();
    let mut leaf = TextLeaf::new("hello", foreign_style_id());
    leaf.measure_text = false;
    let node = phases
        .lease()
        .mount(Some(root), At::End, seg_spec(true), leaf)
        .unwrap();
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    assert_eq!(phases.textless_paints(), 1);
    assert!(segment_glyphs(&delta, node).is_none());
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "does not know")]
fn unknown_style_panics_in_debug() {
    let (cfg, _) = text_config();
    let mut phases = Phases::new(cfg, || {}, Flex::column());
    phases.set_viewport(200, 100, 1.0);
    let root = phases.root();
    let mut leaf = TextLeaf::new("hello", foreign_style_id());
    leaf.measure_text = false;
    phases
        .lease()
        .mount(Some(root), At::End, seg_spec(true), leaf)
        .unwrap();
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
}

#[cfg(not(debug_assertions))]
#[test]
fn unknown_style_counts_and_draws_nothing_in_release() {
    let (cfg, _) = text_config();
    let mut phases = Phases::new(cfg, || {}, Flex::column());
    phases.set_viewport(200, 100, 1.0);
    let root = phases.root();
    let mut leaf = TextLeaf::new("hello", foreign_style_id());
    leaf.measure_text = false;
    let node = phases
        .lease()
        .mount(Some(root), At::End, seg_spec(true), leaf)
        .unwrap();
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    assert_eq!(phases.text().unwrap().unknown_styles(), 1);
    assert!(segment_glyphs(&delta, node).is_none());
}

/// Snapshot of one label's geometry and resolved glyph records at a scale.
#[derive(Debug, PartialEq)]
struct LabelSnapshot {
    rect: [f32; 4],
    bounds: [f32; 4],
    glyphs: Vec<([f32; 2], GlyphKey)>,
}

fn build_f398_window(scale: f32) -> (Phases, [NodeId; 3], Vec<StyleId>) {
    let (cfg, styles) = text_config();
    let mut phases = Phases::new(cfg, || {}, FixedWidthColumn { width: 140.0 });
    phases.set_viewport((320.0 * scale) as u32, (240.0 * scale) as u32, scale);
    let root = phases.root();
    let wrap = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(true),
            TextLeaf::new(
                "Birds gather in groups at the dawn and the breeze stalls across lakes",
                styles[WRAP],
            ),
        )
        .unwrap();
    let single = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(false),
            TextLeaf::new("TEMP 184.25", styles[NUMERIC]),
        )
        .unwrap();
    let ellip = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(false),
            TextLeaf::new(
                "ExtremelyLongInstrumentTitleThatTruncatesCleanly",
                styles[ELLIPSIS],
            ),
        )
        .unwrap();
    (phases, [wrap, single, ellip], styles)
}

fn snapshot_labels(
    phases: &Phases,
    delta: &FrameDelta,
    tracker: &SlotTracker,
    nodes: &[NodeId; 3],
) -> [LabelSnapshot; 3] {
    nodes.map(|node| {
        let (runs, glyphs) = segment_glyphs(delta, node).expect("label written");
        assert_eq!(runs.len(), 1);
        let resolved = glyphs
            .iter()
            .map(|g| (g.origin, tracker.resolve(g.slot).expect("valid slot")))
            .collect();
        LabelSnapshot {
            rect: phases.rect(node).unwrap(),
            bounds: runs[0].bounds,
            glyphs: resolved,
        }
    })
}

/// F-398 scale-change contract (`scale 2.0 -> 1.0 -> 2.0`):
/// - Scale change resets `LocalSlots` (`SLOTS_RESET`) and repaints all visible
///   text in the same frame with zero stale-scale keys/slots.
/// - Every glyph key's device size equals `style.font_size * scale`, matching a
///   fresh window built at that scale bit-for-bit.
/// - Layout in points keeps identical line breaks, glyph counts, and ellipsis
///   cuts across 2x and 1x (sizes in points differ by at most `0.5 pt` from
///   device-pixel ceiling quantization `< 1/scale`).
/// - Returning `2.0 -> 1.0 -> 2.0` matches the initial `2.0` frame bit-for-bit.
#[test]
fn f398_scale_change_two_to_one_to_two_rekeys_same_frame_and_preserves_point_layout() {
    let (mut phases, nodes, _styles) = build_f398_window(2.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut tracker = SlotTracker::default();

    // Frame 1 at 2.0x.
    phases.frame(true, &mut delta);
    tracker.apply(&delta);
    let initial_2x = snapshot_labels(&phases, &delta, &tracker, &nodes);
    assert!(
        initial_2x
            .iter()
            .flat_map(|s| &s.glyphs)
            .all(|(_, key)| key.font_size() == 28.0),
        "all 2x glyphs rastered at 28 device px"
    );
    assert_eq!(phases.recheck_paint(), []);

    // Frame 2: scale 2.0 -> 1.0 (single transition frame, zero stale-scale frames).
    phases.set_viewport(320, 240, 1.0);
    delta.reset();
    let down_frame = phases.frame(false, &mut delta);
    tracker.apply(&delta);
    assert!(down_frame.shown);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    assert_eq!(phases.slot_stats().unwrap().resets, 1);
    assert!(
        delta
            .slot_assignments()
            .iter()
            .all(|a| a.slot.generation() == 2
                && GlyphKey::from_bits(a.key.words()).unwrap().font_size() == 14.0),
        "every slot assignment in 1x transition frame is generation 2 at 14 device px"
    );
    let scaled_1x = snapshot_labels(&phases, &delta, &tracker, &nodes);
    assert_eq!(phases.recheck_paint(), []);

    // Compare against a fresh window built directly at scale 1.0.
    let (mut fresh_1, fresh_1_nodes, _) = build_f398_window(1.0);
    let mut fresh_delta = FrameDelta::with_capacity(CAP);
    let mut fresh_tracker = SlotTracker::default();
    fresh_1.frame(true, &mut fresh_delta);
    fresh_tracker.apply(&fresh_delta);
    let fresh_snap_1 = snapshot_labels(&fresh_1, &fresh_delta, &fresh_tracker, &fresh_1_nodes);
    assert_eq!(
        scaled_1x, fresh_snap_1,
        "transitioned 1x matches fresh 1x bit-for-bit"
    );

    // Layout in points: identical glyph count (same line breaks & ellipsis cut),
    // identical glyph IDs, and logical sizes within <= 0.5 pt (ceiling grid).
    for (at_2x, at_1x) in initial_2x.iter().zip(&scaled_1x) {
        assert_eq!(
            at_2x.glyphs.len(),
            at_1x.glyphs.len(),
            "same glyph count & cut"
        );
        let ids_2x: Vec<u16> = at_2x.glyphs.iter().map(|(_, k)| k.glyph_id()).collect();
        let ids_1x: Vec<u16> = at_1x.glyphs.iter().map(|(_, k)| k.glyph_id()).collect();
        assert_eq!(ids_2x, ids_1x, "identical glyph sequence across 2x and 1x");
        assert!(
            (at_2x.rect[2] - at_1x.rect[2]).abs() <= 0.5,
            "width in points: 2x={} vs 1x={}",
            at_2x.rect[2],
            at_1x.rect[2]
        );
        assert!(
            (at_2x.rect[3] - at_1x.rect[3]).abs() <= 1.0,
            "height in points: 2x={} vs 1x={}",
            at_2x.rect[3],
            at_1x.rect[3]
        );
    }

    // Frame 3: scale 1.0 -> 2.0 (returns bit-for-bit to initial 2x snapshot).
    phases.set_viewport(640, 480, 2.0);
    delta.reset();
    let back_frame = phases.frame(false, &mut delta);
    tracker.apply(&delta);
    assert!(back_frame.shown);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    assert_eq!(phases.slot_stats().unwrap().resets, 2);
    assert!(
        delta
            .slot_assignments()
            .iter()
            .all(|a| a.slot.generation() == 3
                && GlyphKey::from_bits(a.key.words()).unwrap().font_size() == 28.0),
        "every slot assignment in 2x return frame is generation 3 at 28 device px"
    );
    let returned_2x = snapshot_labels(&phases, &delta, &tracker, &nodes);
    assert_eq!(
        returned_2x, initial_2x,
        "2 -> 1 -> 2 returns bit-for-bit to initial 2x"
    );
    assert_eq!(phases.recheck_paint(), []);
}
