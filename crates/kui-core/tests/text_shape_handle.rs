//! Integration & zero-allocation proofs for `F-381b`: per-node retained
//! `ShapeHandle` fast path in `WindowText`, `MeasureCx`, and `PaintCx`.

#[allow(
    dead_code,
    reason = "a feature set that compiles out a size bound leaves its constant unread"
)]
#[path = "support/phases_size.rs"]
mod phases_size;

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use kui_core::cells::Local;
use kui_core::layout::{Constraints, Size};
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    Body, Config, MEASURE, MeasureCx, PAINT, PaintCx, Phases, PlaceCx, Rd, StateId, TextConfig,
    lane,
};
use kui_core::slots::At;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, DeltaFlags, FrameDelta, GlyphKeyBits, GlyphRec, Paint, SlotRef};
use kui_text::{
    DeclaredStyles, FontLibrary, GlyphKey, ShapeHandle, StyleId, TextEngine, TextOverflow,
    TextStyle,
};
use kui_types::Align2;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 512 << 10,
    segments: 256,
    runs: 512,
    edits: 256,
    ids: 512,
};

fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

type ResolvedGlyph = ([f32; 2], GlyphKey, u32);
type ResolvedRun = (Vec<ResolvedGlyph>, [f32; 4], f32);

/// Replay `node`'s painted glyph runs with slot refs resolved to canonical
/// `GlyphKey`s so two windows with different slot assignment histories can be
/// compared record-for-record.
fn replay_glyph_runs(phases: &Phases, node: NodeId) -> Vec<ResolvedRun> {
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.replay(&mut delta);
    let mut slot_map: BTreeMap<u32, (u8, GlyphKeyBits)> = BTreeMap::new();
    if delta.flags.contains(DeltaFlags::FULL) || delta.flags.contains(DeltaFlags::SLOTS_RESET) {
        slot_map.clear();
    }
    for assign in delta.slot_assignments() {
        slot_map.insert(assign.slot.index(), (assign.slot.generation(), assign.key));
    }
    let resolve = |slot: SlotRef| -> GlyphKey {
        let &(generation, bits) = slot_map
            .get(&slot.index())
            .expect("slot must be assigned before glyph draw");
        assert_eq!(generation, slot.generation());
        GlyphKey::from_bits(bits.words()).expect("valid glyph key")
    };
    let seg = delta
        .segments()
        .iter()
        .find(|s| s.id.index() == node.index())
        .expect("node segment");
    delta
        .runs_of(seg)
        .iter()
        .map(|run| {
            let glyphs = delta
                .run_records::<GlyphRec>(run)
                .expect("glyph records")
                .iter()
                .map(|g| (g.origin, resolve(g.slot), g.flags()))
                .collect();
            (glyphs, run.bounds, run.pad)
        })
        .collect()
}

fn assert_live_handle(
    phases: &mut Phases,
    text: &str,
    style: StyleId,
    max_px: Option<u32>,
    scale: f32,
    expected: ShapeHandle,
) -> Size {
    let engine = phases.text_mut().unwrap();
    let shapes_before = engine.shape_invocations();
    let hits_before = engine.handle_hits();
    let probes_before = engine.table_probes();
    let (resolved, shaped) = engine
        .shape_with_handle(text, style, max_px, scale, Some(expected))
        .expect("handle resolves live");
    let size = shaped.size();
    assert_eq!(resolved, expected, "handle stayed live without eviction");
    assert_eq!(
        engine.shape_invocations(),
        shapes_before,
        "live handle must not re-shape"
    );
    assert_eq!(
        engine.handle_hits(),
        hits_before + 1,
        "live handle must take the validated handle fast path"
    );
    assert_eq!(
        engine.table_probes(),
        probes_before,
        "live handle must perform zero hash-table probes"
    );
    size
}

fn library() -> Arc<FontLibrary> {
    static LIBRARY: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIBRARY.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

struct Styles {
    declared: DeclaredStyles,
    body: StyleId,
    bold: StyleId,
    ellipsis: StyleId,
}

fn make_styles() -> Styles {
    let mut declared = DeclaredStyles::new();
    let line = TextStyle::default()
        .max_lines(1)
        .overflow(TextOverflow::Visible);
    let body = declared.declare(&line.font_size(14.0));
    let bold = declared.declare(&line.font_size(16.0).bold());
    let ellipsis = declared.declare(
        &TextStyle::default()
            .font_size(14.0)
            .max_lines(1)
            .overflow(TextOverflow::Ellipsis),
    );
    Styles {
        declared,
        body,
        bold,
        ellipsis,
    }
}

fn window_with_nodes(styles: &Styles, nodes: usize) -> Phases {
    let config = Config {
        nodes,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), styles.declared.clone()));
    Phases::new(config, || {}, ())
}

fn painting_spec(kind: u16) -> MountSpec {
    MountSpec::new(NodeKind::new(kind)).segment(SegmentSpec {
        overlay: false,
        root: false,
    })
}

kui_core::state! {
    struct LabelState {
        text: Local<String>,
        style: Local<StyleId>,
        inset: Local<f32>,
        paint_slot: Local<u16>,
    }
}

struct ReactiveLabel {
    st: StateId<LabelState>,
    use_within: bool,
}

impl ReactiveLabel {
    fn new(st: StateId<LabelState>, use_within: bool) -> Self {
        Self { st, use_within }
    }
}

impl Body for ReactiveLabel {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let st = rd.state(self.st);
        let text = rd.local(&st.text);
        let style = *rd.local(&st.style);
        let inset = *rd.local(&st.inset);
        let m = if self.use_within {
            let max_w = (cx.constraints().max.width - inset).max(0.0);
            cx.text_within(text, style, max_w)
        } else {
            cx.text(text, style)
        };
        if let Some(base) = m.first_baseline {
            cx.set_baseline(base);
        }
        m.size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let st = rd.state(self.st);
        let text = rd.local(&st.text);
        let style = *rd.local(&st.style);
        let inset = *rd.local(&st.inset);
        let slot = *rd.local(&st.paint_slot);
        let paint = Paint::slot(slot);
        if self.use_within {
            let max_w = (cx.committed_max_width() - inset).max(0.0);
            cx.text_str_within([0.0, 0.0], text, style, max_w, Align2::LEFT_TOP, paint);
        } else {
            cx.text_str([0.0, 0.0], text, style, Align2::LEFT_TOP, paint);
        }
    }
}

struct MeasureOnlyLabel {
    text: &'static str,
    style: StyleId,
}

impl Body for MeasureOnlyLabel {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.text(self.text, self.style).size
    }
}

struct StaticLabel {
    text: &'static str,
    style: StyleId,
    use_args: bool,
}

impl Body for StaticLabel {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if self.use_args {
            cx.text_args(format_args!("{}", self.text), self.style).size
        } else {
            cx.text(self.text, self.style).size
        }
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        if self.use_args {
            cx.text(
                [0.0, 0.0],
                format_args!("{}", self.text),
                self.style,
                Align2::LEFT_TOP,
                Paint::slot(1),
            );
        } else {
            cx.text_str(
                [0.0, 0.0],
                self.text,
                self.style,
                Align2::LEFT_TOP,
                Paint::slot(1),
            );
        }
    }
}

#[test]
fn exact_parity_across_scales_bounded_ellipsis_and_paint_only_frames() {
    let styles = make_styles();
    let mut phases = window_with_nodes(&styles, 64);
    let mut delta = FrameDelta::with_capacity(CAP);

    let (st_plain, node_plain, st_cut, node_cut) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let st_plain = lease.insert_state(|cx| LabelState {
            text: cx.local("Instrument Telemetry 42".to_owned()),
            style: cx.local(styles.body),
            inset: cx.local(0.0),
            paint_slot: cx.local(1),
        });
        let node_plain = lease
            .mount(
                Some(root),
                At::End,
                painting_spec(1),
                ReactiveLabel::new(st_plain, false),
            )
            .unwrap();
        let st_cut = lease.insert_state(|cx| LabelState {
            text: cx.local("Very Long Button Label That Ellipsizes Cleanly".to_owned()),
            style: cx.local(styles.ellipsis),
            inset: cx.local(220.0),
            paint_slot: cx.local(2),
        });
        let node_cut = lease
            .mount(
                Some(root),
                At::End,
                painting_spec(2),
                ReactiveLabel::new(st_cut, true),
            )
            .unwrap();
        (st_plain, node_plain, st_cut, node_cut)
    };

    for scale in [1.0_f32, 1.5, 2.0] {
        let vp_w = (320.0 * scale) as u32;
        let vp_h = (200.0 * scale) as u32;
        phases.set_viewport(vp_w, vp_h, scale);
        delta.reset();
        phases.frame(false, &mut delta);

        // Both nodes retained valid handles matching fresh TextEngine shapes.
        let h_plain = phases
            .node_shape_handle(node_plain)
            .expect("plain label retained handle");
        let h_cut = phases
            .node_shape_handle(node_cut)
            .expect("ellipsis label retained handle");

        let max_px_plain = Some((320.0 * scale).floor() as u32);
        let max_px_cut = Some(((320.0 - 220.0) * scale).floor() as u32);
        for (text, style, max_px, handle) in [
            (
                "Instrument Telemetry 42",
                styles.body,
                max_px_plain,
                h_plain,
            ),
            (
                "Very Long Button Label That Ellipsizes Cleanly",
                styles.ellipsis,
                max_px_cut,
                h_cut,
            ),
        ] {
            let resolved = assert_live_handle(&mut phases, text, style, max_px, scale, handle);
            let fresh = phases
                .text_mut()
                .unwrap()
                .shape(text, style, max_px, scale)
                .unwrap()
                .size();
            assert_eq!(resolved, fresh, "scale {scale} handle size matches fresh");
        }
        assert!(
            phases.recheck_paint().is_empty(),
            "recheck_paint matches at scale {scale}"
        );

        // Paint-only frame (tint slot changes, Measure does NOT run): 0 new shapes, handles unchanged!
        let shapes_before = phases.text().unwrap().shape_invocations();
        phases.lease().update(st_plain, |s, m| {
            s.paint_slot.edit(m, |slot| *slot = slot.wrapping_add(1));
        });
        phases.lease().update(st_cut, |s, m| {
            s.paint_slot.edit(m, |slot| *slot = slot.wrapping_add(1));
        });
        delta.reset();
        phases.frame(false, &mut delta);
        assert_eq!(
            phases.text().unwrap().shape_invocations(),
            shapes_before,
            "paint-only frame must not re-shape at scale {scale}"
        );
        assert_eq!(phases.node_shape_handle(node_plain), Some(h_plain));
        assert_eq!(phases.node_shape_handle(node_cut), Some(h_cut));
        assert!(phases.recheck_paint().is_empty());
    }

    assert_edits_refresh_handles(
        &mut phases,
        &mut delta,
        &styles,
        st_plain,
        node_plain,
        st_cut,
        node_cut,
    );
}

fn assert_edits_refresh_handles(
    phases: &mut Phases,
    delta: &mut FrameDelta,
    styles: &Styles,
    st_plain: StateId<LabelState>,
    node_plain: kui_core::node::NodeId,
    st_cut: StateId<LabelState>,
    node_cut: kui_core::node::NodeId,
) {
    let h_before_style = phases.node_shape_handle(node_plain).unwrap();
    phases
        .lease()
        .update(st_plain, |s, m| s.style.set(m, styles.bold));
    delta.reset();
    phases.frame(false, delta);
    let h_after_style = phases.node_shape_handle(node_plain).unwrap();
    assert_ne!(h_after_style, h_before_style, "style edit updates handle");
    assert!(phases.recheck_paint().is_empty());

    phases.lease().update(st_plain, |s, m| {
        s.text.set(m, "Updated Bold Copy".to_owned())
    });
    delta.reset();
    phases.frame(false, delta);
    let h_after_text = phases.node_shape_handle(node_plain).unwrap();
    assert_ne!(h_after_text, h_after_style, "text edit updates handle");
    assert!(phases.recheck_paint().is_empty());

    let h_before_inset = phases.node_shape_handle(node_cut).unwrap();
    phases.lease().update(st_cut, |s, m| s.inset.set(m, 260.0));
    delta.reset();
    phases.frame(false, delta);
    let h_after_inset = phases.node_shape_handle(node_cut).unwrap();
    assert_ne!(h_after_inset, h_before_inset, "width cut updates handle");
    assert!(phases.recheck_paint().is_empty());
}

#[test]
fn cache_eviction_refreshes_stale_handle_in_paint_and_measure() {
    let styles = make_styles();
    let mut phases = window_with_nodes(&styles, 32);
    phases.set_viewport(320, 120, 2.0);
    let mut delta = FrameDelta::with_capacity(CAP);

    let node = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                painting_spec(1),
                StaticLabel {
                    text: "Cache Eviction Survivor",
                    style: styles.body,
                    use_args: false,
                },
            )
            .unwrap()
    };

    phases.frame(true, &mut delta);
    let stored_before = phases.stored_segment(node).expect("published segment");
    let h_initial = phases.node_shape_handle(node).expect("initial handle");
    assert_live_handle(
        &mut phases,
        "Cache Eviction Survivor",
        styles.body,
        Some(320),
        2.0,
        h_initial,
    );

    // Flood the 10,000-entry ShapeCache across two frames so `h_initial` is evicted.
    {
        let engine = phases.text_mut().unwrap();
        engine.begin_frame();
        for i in 0..5_500_u32 {
            let s = format!("evict-wave-a-{i}");
            let _ = engine.shape(&s, styles.body, None, 2.0);
        }
        engine.begin_frame();
        for i in 0..5_500_u32 {
            let s = format!("evict-wave-b-{i}");
            let _ = engine.shape(&s, styles.body, None, 2.0);
        }
    }

    // Repaint ONLY (no Measure): Paint rejects stale handle, reshapes identically, and refreshes slot!
    let shapes_before_paint = phases.text().unwrap().shape_invocations();
    phases.lease().dirty(node, LaneBits::from_bits(1 << PAINT));
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        phases.text().unwrap().shape_invocations(),
        shapes_before_paint + 1,
        "flood must have evicted initial handle so Paint reshapes once"
    );
    let h_after_paint = phases
        .node_shape_handle(node)
        .expect("refreshed handle after Paint");
    assert_ne!(
        h_after_paint, h_initial,
        "Paint must store refreshed handle after cache eviction"
    );
    assert_live_handle(
        &mut phases,
        "Cache Eviction Survivor",
        styles.body,
        Some(320),
        2.0,
        h_after_paint,
    );
    assert_eq!(
        phases.stored_segment(node).unwrap().records,
        stored_before.records,
        "eviction recovery must draw identical glyph records"
    );
    assert!(phases.recheck_paint().is_empty());

    // Flood again and trigger Measure: Measure refreshes handle, then Paint hits it with 0 extra shapes!
    {
        let engine = phases.text_mut().unwrap();
        engine.begin_frame();
        for i in 0..5_500_u32 {
            let s = format!("evict-wave-c-{i}");
            let _ = engine.shape(&s, styles.body, None, 2.0);
        }
        engine.begin_frame();
        for i in 0..5_500_u32 {
            let s = format!("evict-wave-d-{i}");
            let _ = engine.shape(&s, styles.body, None, 2.0);
        }
    }
    let shapes_before = phases.text().unwrap().shape_invocations();
    phases.relayout_all();
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        phases.text().unwrap().shape_invocations(),
        shapes_before + 1,
        "Measure shapes once on eviction and Paint hits the refreshed handle"
    );
    let h_after_measure = phases.node_shape_handle(node).unwrap();
    assert_ne!(h_after_measure, h_after_paint);
    assert_live_handle(
        &mut phases,
        "Cache Eviction Survivor",
        styles.body,
        Some(320),
        2.0,
        h_after_measure,
    );
}

#[test]
fn unmount_and_slot_reuse_stay_sound_across_text_and_style_changes() {
    let styles = make_styles();
    let mut phases = window_with_nodes(&styles, 32);
    phases.set_viewport(300, 100, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);

    let node_a = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                painting_spec(1),
                StaticLabel {
                    text: "First Occupant",
                    style: styles.body,
                    use_args: false,
                },
            )
            .unwrap()
    };
    phases.frame(true, &mut delta);
    let idx_a = node_a.index();
    let h_a = phases.node_shape_handle(node_a).unwrap();
    let seg_a = phases.stored_segment(node_a).unwrap().records;

    // Unmount A: stale NodeId returns None from node_shape_handle.
    phases.lease().unmount(node_a).unwrap();
    assert_eq!(phases.node_shape_handle(node_a), None);

    // Mount B into the recycled slot with completely different text & style.
    let node_b = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                painting_spec(1),
                StaticLabel {
                    text: "Second Different Occupant",
                    style: styles.bold,
                    use_args: true,
                },
            )
            .unwrap()
    };
    assert_eq!(node_b.index(), idx_a, "slot index recycled");
    assert_ne!(node_b, node_a, "generation bumped");
    assert_eq!(
        phases.node_shape_handles(node_b),
        [None, None],
        "unmounting A cleared the recycled slot before B ever measured"
    );

    delta.reset();
    phases.frame(false, &mut delta);
    let h_b = phases.node_shape_handle(node_b).unwrap();
    let seg_b = phases.stored_segment(node_b).unwrap().records;
    assert_ne!(h_b, h_a, "recycled slot updated to new occupant's handle");
    assert_ne!(seg_b, seg_a, "new occupant draws its own glyphs");
    assert!(phases.recheck_paint().is_empty());

    // Exact match against a fresh window mounting only B (both rect and resolved glyph records).
    let mut fresh = window_with_nodes(&styles, 32);
    fresh.set_viewport(300, 100, 1.0);
    let fresh_b = {
        let mut lease = fresh.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                painting_spec(1),
                StaticLabel {
                    text: "Second Different Occupant",
                    style: styles.bold,
                    use_args: true,
                },
            )
            .unwrap()
    };
    let mut fresh_delta = FrameDelta::with_capacity(CAP);
    fresh.frame(true, &mut fresh_delta);
    assert_eq!(phases.rect(node_b), fresh.rect(fresh_b));
    assert_eq!(
        replay_glyph_runs(&phases, node_b),
        replay_glyph_runs(&fresh, fresh_b),
        "reused slot must match a fresh window's glyph records, bounds, and pad"
    );
}

struct DualTextNode {
    title: &'static str,
    subtitle: &'static str,
    title_style: StyleId,
    sub_style: StyleId,
}

impl Body for DualTextNode {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let a = cx.text(self.title, self.title_style);
        let b = cx.text(self.subtitle, self.sub_style);
        Size::new(
            a.size.width.max(b.size.width),
            a.size.height + b.size.height,
        )
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.text_str(
            [0.0, 0.0],
            self.title,
            self.title_style,
            Align2::LEFT_TOP,
            Paint::slot(1),
        );
        cx.text_str(
            [0.0, 20.0],
            self.subtitle,
            self.sub_style,
            Align2::LEFT_TOP,
            Paint::slot(2),
        );
    }
}

#[test]
fn multi_text_node_parity_and_recheck_preserves_handle() {
    let styles = make_styles();
    let mut phases = window_with_nodes(&styles, 32);
    phases.set_viewport(320, 160, 2.0);
    let mut delta = FrameDelta::with_capacity(CAP);

    let node = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                painting_spec(1),
                DualTextNode {
                    title: "Primary Heading",
                    subtitle: "Secondary Detail Line",
                    title_style: styles.bold,
                    sub_style: styles.body,
                },
            )
            .unwrap()
    };

    phases.frame(true, &mut delta);

    // Exact record-for-record parity against a fresh window.
    let mut fresh = window_with_nodes(&styles, 32);
    fresh.set_viewport(320, 160, 2.0);
    let fresh_node = {
        let mut lease = fresh.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                painting_spec(1),
                DualTextNode {
                    title: "Primary Heading",
                    subtitle: "Secondary Detail Line",
                    title_style: styles.bold,
                    sub_style: styles.body,
                },
            )
            .unwrap()
    };
    let mut fresh_delta = FrameDelta::with_capacity(CAP);
    fresh.frame(true, &mut fresh_delta);
    assert_eq!(phases.rect(node), fresh.rect(fresh_node));
    assert_eq!(
        replay_glyph_runs(&phases, node),
        replay_glyph_runs(&fresh, fresh_node),
        "dual-text node must match a fresh window's exact glyph records"
    );

    // Both inline handles (slot 0 = title, slot 1 = subtitle) are retained and
    // hit with zero table probes on steady Measure + Paint frames!
    let handles = phases.node_shape_handles(node);
    let h0 = handles[0].expect("slot 0 retains title handle");
    let h1 = handles[1].expect("slot 1 retains subtitle handle");
    assert_ne!(h0, h1, "title and subtitle occupy distinct inline slots");
    assert_live_handle(
        &mut phases,
        "Primary Heading",
        styles.bold,
        Some(640),
        2.0,
        h0,
    );
    assert_live_handle(
        &mut phases,
        "Secondary Detail Line",
        styles.body,
        Some(640),
        2.0,
        h1,
    );

    let hits_before = phases.text().unwrap().handle_hits();
    let probes_before = phases.text().unwrap().table_probes();
    phases
        .lease()
        .dirty(node, LaneBits::from_bits((1 << MEASURE) | (1 << PAINT)));
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        phases.text().unwrap().handle_hits() - hits_before,
        4,
        "dual-text Measure + Paint must score 4 validated handle hits"
    );
    assert_eq!(
        phases.text().unwrap().table_probes() - probes_before,
        0,
        "dual-text steady frame must perform 0 table probes"
    );

    // Recheck paints both strings via the read-only path without mutating handles.
    assert!(phases.recheck_paint().is_empty());
    assert_eq!(phases.node_shape_handles(node), [Some(h0), Some(h1)]);
}

#[test]
fn recheck_paint_never_mutates_cached_handle_even_on_divergent_text() {
    let styles = make_styles();
    let mut phases = window_with_nodes(&styles, 32);
    phases.set_viewport(320, 160, 2.0);
    let mut delta = FrameDelta::with_capacity(CAP);

    let st = phases.lease().insert_state(|cx| LabelState {
        text: cx.local("Alpha".to_owned()),
        style: cx.local(styles.body),
        inset: cx.local(0.0),
        paint_slot: cx.local(1),
    });
    struct FirstThenSecond(StateId<LabelState>);
    impl Body for FirstThenSecond {
        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let st = rd.state(self.0);
            let style = *rd.local(&st.style);
            cx.text("Alpha", style).size
        }
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let st = rd.state(self.0);
            let style = *rd.local(&st.style);
            let label = if cx.is_recheck() { "Beta" } else { "Alpha" };
            cx.text_str([0.0, 0.0], label, style, Align2::LEFT_TOP, Paint::slot(1));
        }
    }
    let probe = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, painting_spec(3), FirstThenSecond(st))
            .unwrap()
    };
    phases.frame(true, &mut delta);
    let h_alpha = phases.node_shape_handle(probe).unwrap();
    let differs = phases.recheck_paint();
    assert!(differs.contains(&probe), "recheck noticed Beta != Alpha");
    assert_eq!(
        phases.node_shape_handle(probe),
        Some(h_alpha),
        "recheck_paint must never overwrite probe's cached handle with Beta's handle"
    );
}

#[test]
fn triple_text_node_hits_first_two_slots_and_bypasses_third_with_exact_parity() {
    let styles = make_styles();
    let mut phases = window_with_nodes(&styles, 32);
    phases.set_viewport(320, 160, 2.0);
    let mut delta = FrameDelta::with_capacity(CAP);

    struct TripleTextNode(StyleId);
    impl Body for TripleTextNode {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let a = cx.text("Line One", self.0).size;
            let b = cx.text("Line Two", self.0).size;
            let c = cx.text("Line Three", self.0).size;
            Size::new(
                a.width.max(b.width).max(c.width),
                a.height + b.height + c.height,
            )
        }
        fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            cx.text_str(
                [0.0, 0.0],
                "Line One",
                self.0,
                Align2::LEFT_TOP,
                Paint::slot(1),
            );
            cx.text_str(
                [0.0, 18.0],
                "Line Two",
                self.0,
                Align2::LEFT_TOP,
                Paint::slot(1),
            );
            cx.text_str(
                [0.0, 36.0],
                "Line Three",
                self.0,
                Align2::LEFT_TOP,
                Paint::slot(1),
            );
        }
    }
    let tri = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                painting_spec(4),
                TripleTextNode(styles.body),
            )
            .unwrap()
    };
    phases.frame(true, &mut delta);
    let tri_h = phases.node_shape_handles(tri);
    let hits_tri = phases.text().unwrap().handle_hits();
    let probes_tri = phases.text().unwrap().table_probes();
    phases
        .lease()
        .dirty(tri, LaneBits::from_bits((1 << MEASURE) | (1 << PAINT)));
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        phases.node_shape_handles(tri),
        tri_h,
        "call 2 does not thrash slots 0..2"
    );
    assert_eq!(
        phases.text().unwrap().handle_hits() - hits_tri,
        4,
        "calls 0 & 1 hit on both Measure and Paint"
    );
    assert_eq!(
        phases.text().unwrap().table_probes() - probes_tri,
        2,
        "only call 2 probes the hash table (once in Measure, once in Paint)"
    );
    assert!(phases.recheck_paint().is_empty());
}

kui_core::state! {
    struct DryProbeState {
        ask_narrow: Local<bool>,
    }
}

struct DryProbingParent {
    st: StateId<DryProbeState>,
}

impl Body for DryProbingParent {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let ask_narrow = *rd.local(&rd.state(self.st).ask_narrow);
        let child = cx.first_child().expect("child");
        if ask_narrow {
            // Dry query at narrow width (triggers ellipsis cut!), while real commit stays wide!
            let _ = cx.size_of(child, Constraints::loose(Size::new(60.0, 40.0)));
        }
        cx.measure(child, Constraints::loose(Size::new(300.0, 40.0)))
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, 0.0, 0.0);
        }
    }
}

#[test]
fn measure_records_handle_and_dry_query_preserves_committed_handle() {
    let styles = make_styles();
    let mut phases = window_with_nodes(&styles, 32);
    phases.set_viewport(320, 100, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);

    let (st, child) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let st = lease.insert_state(|cx| DryProbeState {
            ask_narrow: cx.local(false),
        });
        let parent = lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(1)),
                DryProbingParent { st },
            )
            .unwrap();
        let child = lease
            .mount(
                Some(parent),
                At::End,
                MountSpec::new(NodeKind::new(2)), // non-painting: ONLY Measure runs!
                MeasureOnlyLabel {
                    text: "Wide Label That Clips When Probed Narrow",
                    style: styles.ellipsis,
                },
            )
            .unwrap();
        (st, child)
    };

    phases.frame(true, &mut delta);
    let h_wide = phases
        .node_shape_handle(child)
        .expect("Measure must record ShapeHandle even on non-painting nodes");

    // Trigger parent Measure with a narrow dry query while child commits at the same wide size.
    let visits_before = phases.visits();
    let shapes_before = phases.text().unwrap().shape_invocations();
    phases.lease().update(st, |s, m| {
        s.ask_narrow.set(m, true);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    let visits = phases.visits().since(visits_before);
    assert_eq!(
        visits.lane(MEASURE),
        1,
        "only parent re-ran commit Measure; child commit hit the layout cache after its dry run"
    );
    assert_eq!(
        phases.text().unwrap().shape_invocations(),
        shapes_before + 1,
        "positive control: narrow dry query actually shaped the clipped text"
    );
    assert_eq!(
        phases.node_shape_handle(child),
        Some(h_wide),
        "transient dry query must not clobber child's committed ShapeHandle"
    );
}

#[test]
fn nodes_past_initial_config_capacity_grow_handle_table() {
    let styles = make_styles();
    // Deliberately tiny initial Config::nodes = 4 so mounting 12 text nodes hits store_node_shape growth.
    let mut phases = window_with_nodes(&styles, 4);
    phases.set_viewport(320, 200, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);

    let mut nodes = Vec::new();
    {
        let mut lease = phases.lease();
        let root = lease.root();
        for i in 0..12_u16 {
            let n = lease
                .mount(
                    Some(root),
                    At::End,
                    painting_spec(10 + i),
                    StaticLabel {
                        text: "Overflow Node",
                        style: styles.body,
                        use_args: false,
                    },
                )
                .unwrap();
            nodes.push(n);
        }
    }

    phases.frame(true, &mut delta);
    for &n in &nodes {
        let h = phases
            .node_shape_handle(n)
            .expect("node past initial Config::nodes must still store ShapeHandle");
        assert_live_handle(&mut phases, "Overflow Node", styles.body, Some(320), 1.0, h);
    }
    assert!(phases.recheck_paint().is_empty());
}

kui_core::state! {
    struct ProbeToggle {
        stage: Local<u8>,
    }
}

struct ToggleMeasureLabel {
    st: StateId<ProbeToggle>,
    style: StyleId,
}

impl Body for ToggleMeasureLabel {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if *rd.local(&rd.state(self.st).stage) >= 2 {
            let _ = cx.text("Steady Handle Label", self.style);
        } else {
            let _ = cx.text("", self.style);
        }
        Size::new(200.0, 20.0)
    }
}

#[test]
fn steady_text_frames_allocate_nothing_with_planted_box_control() {
    // Allocator-wiring check: confirm Counting global allocator sees heap allocations.
    // The real pre-sizing control for `node_shapes` is `pre_sized_probe` at slot 97 below.
    let (control_allocs, boxed) = allocations(|| std::hint::black_box(Box::new(9_u64)));
    assert!(
        control_allocs >= 1,
        "Counting global allocator must register >= 1 alloc, got {control_allocs}"
    );
    drop(boxed);

    // Zero bytes added to Phases in non-mutants builds.
    // The overflow counter's count and last offender are test-only.
    #[cfg(not(any(feature = "mutants", feature = "counters")))]
    assert!(
        std::mem::size_of::<Phases>() <= phases_size::PHASES_BYTES,
        "Phases grew past {} B: {}",
        phases_size::PHASES_BYTES,
        std::mem::size_of::<Phases>()
    );

    let styles = make_styles();
    let mut phases = window_with_nodes(&styles, 128);
    phases.set_viewport(640, 480, 2.0);
    let mut delta = FrameDelta::with_capacity(CAP);

    // Mount 16 painting text nodes (slots 1..=16), 80 plain nodes (17..=96),
    // and one toggle probe at slot 97 (< 128) so `Vec::new()` would have
    // capacity <= 32 after warm-up and reallocate on slot 97, whereas
    // pre-sized `vec![None; config.nodes]` allocates 0 bytes!
    let mut nodes = Vec::new();
    let (probe_st, pre_sized_probe) = {
        let mut lease = phases.lease();
        let root = lease.root();
        for i in 0..16_u16 {
            let n = lease
                .mount(
                    Some(root),
                    At::End,
                    painting_spec(100 + i),
                    StaticLabel {
                        text: "Steady Handle Label",
                        style: styles.body,
                        use_args: i % 2 == 1,
                    },
                )
                .unwrap();
            nodes.push(n);
        }
        for _ in 0..80 {
            lease
                .mount(Some(root), At::End, MountSpec::new(NodeKind::new(50)), ())
                .unwrap();
        }
        let probe_st = lease.insert_state(|cx| ProbeToggle { stage: cx.local(0) });
        let probe = lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(200)),
                ToggleMeasureLabel {
                    st: probe_st,
                    style: styles.body,
                },
            )
            .unwrap();
        (probe_st, probe)
    };

    // Warm up layout, ShapeCache, glyph slots, marks.srcs, and Work::flat[PAINT] capacity.
    phases.frame(true, &mut delta);
    {
        let mut lease = phases.lease();
        lease.update(probe_st, |s, m| {
            s.stage.set(m, 1);
        });
        for &n in &nodes {
            lease.dirty(n, LaneBits::from_bits(1 << PAINT));
        }
    }
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        phases.node_shape_handle(pre_sized_probe),
        None,
        "empty text during warm-up leaves slot 97 untouched"
    );

    let shapes_before = phases.text().unwrap().shape_invocations();
    let mut steady_hits = 0_u64;
    let mut steady_probes = 0_u64;
    let (steady_allocs, ()) = allocations(|| {
        // First frame flips `pre_sized_probe` to measure the warm cached string
        // into pre-sized slot 97: 0 allocs iff `node_shapes` was pre-sized!
        phases.lease().update(probe_st, |s, m| {
            s.stage.set(m, 2);
        });
        delta.reset();
        phases.frame(false, &mut delta);

        // 100 steady Paint-only frames across all 16 painting text nodes:
        // every single node hits its retained ShapeHandle (no hash, no probe,
        // one byte compare) with 0 allocs, 0 shapes, 1,600 handle hits, and 0 table probes!
        let hits_start = phases.text().unwrap().handle_hits();
        let probes_start = phases.text().unwrap().table_probes();
        for _ in 0..100 {
            {
                let mut lease = phases.lease();
                for &n in &nodes {
                    lease.dirty(n, LaneBits::from_bits(1 << PAINT));
                }
            }
            delta.reset();
            phases.frame(false, &mut delta);
        }
        steady_hits = phases.text().unwrap().handle_hits() - hits_start;
        steady_probes = phases.text().unwrap().table_probes() - probes_start;
    });

    assert_eq!(
        steady_hits, 1_600,
        "16 nodes x 100 steady Paint frames must take the validated handle fast path 1,600 times"
    );
    assert_eq!(
        steady_probes, 0,
        "steady Paint frames must perform 0 hash-table probes"
    );
    assert_eq!(
        phases.text().unwrap().shape_invocations(),
        shapes_before,
        "steady frames must incur zero new shape misses"
    );
    assert!(
        phases.node_shape_handle(pre_sized_probe).is_some(),
        "pre-sized probe stored its handle"
    );
    assert_eq!(
        steady_allocs, 0,
        "steady text handle frames must allocate 0 heap blocks, got {steady_allocs}"
    );
}

#[test]
fn engine_swap_and_scale_change_paint_only_frame_preserve_parity() {
    let styles = make_styles();
    let mut phases = window_with_nodes(&styles, 32);
    phases.set_viewport(320, 120, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);

    let node = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                painting_spec(1),
                StaticLabel {
                    text: "Engine Swap & Scale Check",
                    style: styles.body,
                    use_args: false,
                },
            )
            .unwrap()
    };
    phases.frame(true, &mut delta);
    let h_engine1 = phases.node_shape_handle(node).unwrap();

    // Swap out the window's TextEngine through `Phases::text_mut()`: the old
    // handle's engine_tag must reject cleanly and refresh without wrong glyphs.
    let (replacement, _) = TextEngine::prepared(&library(), &styles.declared);
    *phases.text_mut().unwrap() = replacement;
    phases.lease().dirty(node, LaneBits::from_bits(1 << PAINT));
    delta.reset();
    phases.frame(false, &mut delta);
    let h_engine2 = phases.node_shape_handle(node).unwrap();
    assert_ne!(h_engine2, h_engine1, "engine swap refreshed handle");
    assert_live_handle(
        &mut phases,
        "Engine Swap & Scale Check",
        styles.body,
        Some(320),
        1.0,
        h_engine2,
    );
    assert!(phases.recheck_paint().is_empty());

    // Scale change followed by a Paint-only frame (no Measure re-run): old 1x
    // handle must reject on scale mismatch and refresh cleanly to 2x.
    phases.set_viewport(640, 240, 2.0);
    let h_before_2x = phases.node_shape_handle(node).unwrap();
    phases.lease().dirty(node, LaneBits::from_bits(1 << PAINT));
    delta.reset();
    phases.frame(false, &mut delta);
    let h_after_2x = phases.node_shape_handle(node).unwrap();
    assert_ne!(h_after_2x, h_before_2x, "2x frame refreshed 1x handle");
    assert!(phases.recheck_paint().is_empty());

    let mut fresh = window_with_nodes(&styles, 32);
    fresh.set_viewport(640, 240, 2.0);
    let fresh_node = {
        let mut lease = fresh.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                painting_spec(1),
                StaticLabel {
                    text: "Engine Swap & Scale Check",
                    style: styles.body,
                    use_args: false,
                },
            )
            .unwrap()
    };
    let mut fresh_delta = FrameDelta::with_capacity(CAP);
    fresh.frame(true, &mut fresh_delta);
    assert_eq!(
        replay_glyph_runs(&phases, node),
        replay_glyph_runs(&fresh, fresh_node),
        "2x refreshed handle must match a fresh 2x window record-for-record"
    );
}

kui_core::state! {
    struct Price {
        cents: Local<u64>,
    }
}

struct MeasureOnlyCounter {
    state: StateId<Price>,
    style: StyleId,
}

impl Body for MeasureOnlyCounter {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let cents = *rd.local(&rd.state(self.state).cents);
        cx.text_args(
            format_args!("{}.{:02}", cents / 100, cents % 100),
            self.style,
        )
        .size
    }
}

struct TickingPainter {
    state: StateId<Price>,
    style: StyleId,
}

impl Body for TickingPainter {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let cents = *rd.local(&rd.state(self.state).cents);
        cx.text_args(
            format_args!("{}.{:02}", cents / 100, cents % 100),
            self.style,
        )
        .size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let cents = *rd.local(&rd.state(self.state).cents);
        cx.text(
            [0.0, 0.0],
            format_args!("{}.{:02}", cents / 100, cents % 100),
            self.style,
            Align2::LEFT_TOP,
            Paint::slot(1),
        );
    }
}

/// `F-R3`: a measure-only ticking node (like `core/layout_text_1k`) misses its
/// handle on every call, enters bypass after 4 consecutive misses (dropping the
/// handle so it calls `engine.shape` directly with 0 handle checks), and
/// automatically re-seeds and regains handle hits once it stabilizes and the
/// `u8` reprobe counter wraps.
#[test]
fn measure_only_counter_bypasses_handle_and_recovers_after_reprobe() {
    let styles = make_styles();
    let mut phases = window_with_nodes(&styles, 16);
    phases.set_viewport(400, 120, 1.0);
    let state = phases.lease().insert_state(|cx| Price {
        cents: cx.local(10_000),
    });
    let root = phases.root();
    let node = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(30)),
            MeasureOnlyCounter {
                state,
                style: styles.body,
            },
        )
        .unwrap();

    let mut delta = FrameDelta::with_capacity(CAP);
    // Miss 1 (initial frame): handle seeded, misses == 1.
    phases.frame(true, &mut delta);
    assert!(phases.node_shape_handle(node).is_some());

    // Misses 2, 3, 4: enters bypass on miss 4 and drops handle to None.
    for tick in 1..=3_u64 {
        phases
            .lease()
            .update(state, move |s, m| s.cents.set(m, 10_000 + tick));
        delta.reset();
        phases.frame(false, &mut delta);
    }
    assert_eq!(
        phases.node_shape_handle(node),
        None,
        "4 consecutive measure-only misses must enter volatile bypass"
    );

    // While bypassed (252 calls: misses = 4..=255), even an unchanging dirty
    // Measure bypasses directly to engine.shape (0 handle hits).
    let hits_before = phases.text().unwrap().handle_hits();
    for _ in 0..252 {
        phases
            .lease()
            .dirty(node, LaneBits::from_bits(1 << MEASURE));
        delta.reset();
        phases.frame(false, &mut delta);
    }
    assert_eq!(phases.text().unwrap().handle_hits(), hits_before);
    assert_eq!(phases.node_shape_handle(node), None);

    // Call 253: u8 wrapped to 0 -> re-seeds handle on Measure.
    phases
        .lease()
        .dirty(node, LaneBits::from_bits(1 << MEASURE));
    delta.reset();
    phases.frame(false, &mut delta);
    assert!(
        phases.node_shape_handle(node).is_some(),
        "reprobe after wrap must re-seed the handle"
    );

    // Next Measure with unchanged text hits the recovered handle with 0 probes!
    let h0 = phases.text().unwrap().handle_hits();
    let p0 = phases.text().unwrap().table_probes();
    phases
        .lease()
        .dirty(node, LaneBits::from_bits(1 << MEASURE));
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(phases.text().unwrap().handle_hits(), h0 + 1);
    assert_eq!(phases.text().unwrap().table_probes(), p0);
}

/// `F-R3`: a ticking node that both measures and paints resets its miss counter
/// inline on Paint's handle hit (`0 -> 1 -> 0`) on every frame, so it NEVER
/// enters bypass and Paint earns a validated handle hit on every tick.
#[test]
fn ticking_painter_stays_on_handle_path_every_frame() {
    let styles = make_styles();
    let mut phases = window_with_nodes(&styles, 16);
    phases.set_viewport(400, 120, 1.0);
    let state = phases.lease().insert_state(|cx| Price {
        cents: cx.local(20_000),
    });
    let root = phases.root();
    let node = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            painting_spec(31),
            TickingPainter {
                state,
                style: styles.body,
            },
        )
        .unwrap();

    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    assert!(phases.node_shape_handle(node).is_some());

    let hits_before = phases.text().unwrap().handle_hits();
    for tick in 1..=20_u64 {
        phases
            .lease()
            .update(state, move |s, m| s.cents.set(m, 20_000 + tick));
        delta.reset();
        phases.frame(false, &mut delta);
        assert!(
            phases.node_shape_handle(node).is_some(),
            "ticking painter must never bypass on tick {tick}"
        );
    }
    assert_eq!(
        phases.text().unwrap().handle_hits() - hits_before,
        20,
        "every tick's Paint must hit Measure's fresh ShapeHandle"
    );
    assert_eq!(phases.recheck_paint(), []);
}

/// `F-R7`: unmounting a bypassed volatile node resets its `misses` counter in
/// `WindowText::on_unmount`, so a fresh node mounted into the recycled slot
/// immediately seeds and hits its handle instead of inheriting bypass.
#[test]
fn unmount_clears_volatile_miss_state_on_slot_reuse() {
    let styles = make_styles();
    let mut phases = window_with_nodes(&styles, 16);
    phases.set_viewport(400, 120, 1.0);
    let state = phases.lease().insert_state(|cx| Price {
        cents: cx.local(30_000),
    });
    let root = phases.root();
    let counter = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(32)),
            MeasureOnlyCounter {
                state,
                style: styles.body,
            },
        )
        .unwrap();
    let slot_index = counter.index();

    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    for tick in 1..=3_u64 {
        phases
            .lease()
            .update(state, move |s, m| s.cents.set(m, 30_000 + tick));
        delta.reset();
        phases.frame(false, &mut delta);
    }
    assert_eq!(phases.node_shape_handle(counter), None, "counter in bypass");

    phases.lease().unmount(counter).unwrap();
    let fresh = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            painting_spec(33),
            StaticLabel {
                text: "Recycled Steady",
                style: styles.body,
                use_args: false,
            },
        )
        .unwrap();
    assert_eq!(fresh.index(), slot_index, "slot index was recycled");

    delta.reset();
    phases.frame(false, &mut delta);
    assert!(
        phases.node_shape_handle(fresh).is_some(),
        "new node in recycled slot must not inherit volatile bypass"
    );
    let h0 = phases.text().unwrap().handle_hits();
    let p0 = phases.text().unwrap().table_probes();
    phases.lease().dirty(fresh, LaneBits::from_bits(1 << PAINT));
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(phases.text().unwrap().handle_hits(), h0 + 1);
    assert_eq!(phases.text().unwrap().table_probes(), p0);
}

#[cfg(target_os = "macos")]
fn bench_dirty_nodes(
    phases: &mut Phases,
    nodes: &[NodeId],
    lanes: LaneBits,
    warm: u64,
    meas: u64,
) -> (u64, u64, u64) {
    use kui_counters::cpu::CpuReading;
    use std::hint::black_box;

    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 1024 << 10,
        segments: nodes.len() + 8,
        runs: 2 * nodes.len() + 8,
        edits: 16,
        ids: 16,
    });
    phases.frame(true, &mut delta);
    delta.reset();
    for _ in 0..warm {
        {
            let mut lease = phases.lease();
            for &n in nodes {
                lease.dirty(n, lanes);
            }
        }
        black_box(phases.frame(false, &mut delta));
        delta.reset();
    }
    let h0 = phases.text().unwrap().handle_hits();
    let p0 = phases.text().unwrap().table_probes();
    let t0 = CpuReading::start();
    for _ in 0..meas {
        {
            let mut lease = phases.lease();
            for &n in nodes {
                lease.dirty(n, lanes);
            }
        }
        black_box(phases.frame(false, &mut delta));
        delta.reset();
    }
    let insn = CpuReading::end().since(t0).thread_instructions / meas;
    let hits = (phases.text().unwrap().handle_hits() - h0) / meas;
    let probes = (phases.text().unwrap().table_probes() - p0) / meas;
    (insn, hits, probes)
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "timed: run with --release --ignored --nocapture --test-threads=1"]
fn shape_handle_frame_bench() {
    use kui_core::ab::{TextLoad, TextStep};
    use kui_core::node::RecordReserve;
    use kui_counters::cpu::CpuReading;
    use std::hint::black_box;

    const N: usize = 1_000;
    const WARM: u64 = 60;
    const MEAS: u64 = 200;

    let styles = make_styles();
    let spec = MountSpec {
        reserve: RecordReserve::NONE.glyph_run(48),
        ..painting_spec(99)
    };

    let mut steady = window_with_nodes(&styles, N + 8);
    steady.set_viewport(800, 600, 1.0);
    let steady_nodes: Vec<NodeId> = {
        let mut lease = steady.lease();
        let root = lease.root();
        (0..N)
            .map(|i| {
                lease
                    .mount(
                        Some(root),
                        At::End,
                        spec,
                        StaticLabel {
                            text: Box::leak(format!("Label {i}").into_boxed_str()),
                            style: styles.body,
                            use_args: false,
                        },
                    )
                    .unwrap()
            })
            .collect()
    };
    let (steady_insn, steady_hits, steady_probes) = bench_dirty_nodes(
        &mut steady,
        &steady_nodes,
        LaneBits::from_bits(1 << PAINT),
        WARM,
        MEAS,
    );

    let mut dual = window_with_nodes(&styles, N + 8);
    dual.set_viewport(800, 600, 1.0);
    let dual_nodes: Vec<NodeId> = {
        let mut lease = dual.lease();
        let root = lease.root();
        (0..N)
            .map(|i| {
                lease
                    .mount(
                        Some(root),
                        At::End,
                        spec,
                        DualTextNode {
                            title: Box::leak(format!("Title {i}").into_boxed_str()),
                            subtitle: Box::leak(format!("Subtitle detail {i}").into_boxed_str()),
                            title_style: styles.bold,
                            sub_style: styles.body,
                        },
                    )
                    .unwrap()
            })
            .collect()
    };
    let (dual_insn, dual_hits, dual_probes) = bench_dirty_nodes(
        &mut dual,
        &dual_nodes,
        LaneBits::from_bits((1 << MEASURE) | (1 << PAINT)),
        WARM,
        MEAS,
    );

    let mut load = TextLoad::new(TextStep::ResizeSeen, library());
    for k in 0..WARM {
        black_box(load.frame(k));
    }
    let rh0 = load.phases().text().unwrap().handle_hits();
    let rp0 = load.phases().text().unwrap().table_probes();
    let rt0 = CpuReading::start();
    for k in 0..MEAS {
        black_box(load.frame(k));
    }
    let resize_insn = CpuReading::end().since(rt0).thread_instructions / MEAS;
    let resize_hits = (load.phases().text().unwrap().handle_hits() - rh0) / MEAS;
    let resize_probes = (load.phases().text().unwrap().table_probes() - rp0) / MEAS;

    println!(
        "2H_BYPASS steady_paint_1k={steady_insn} (hits={steady_hits}, probes={steady_probes}) \
         dual_text_1k={dual_insn} (hits={dual_hits}, probes={dual_probes}) \
         resize_seen_1k={resize_insn} (hits={resize_hits}, probes={resize_probes})"
    );
}
