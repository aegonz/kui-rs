//! Integration tests for `PaintCx::numeric`, `MeasureCx::numeric`, `Num`,
//! `NumBuf`, 1x integer digit pitch, stable measured ink envelopes, fallbacks,
//! `F-398` scale transitions, and `Memo<NumBuf>` sub-precision backdating.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use kui_core::layout::{Align2, Constraints, Size};
use kui_core::node::{MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{
    Body, Config, MEASURE, MeasureCx, Memo, PAINT, PLACE, PaintCx, Phases, PlaceCx, Rd, StateId,
    TextConfig, lane,
};
use kui_core::slots::At;
use kui_core::{Num, NumBuf};
use kui_records::{
    AA_PAD_PX, DeltaFlags, FrameDelta, GlyphKeyBits, GlyphRec, Paint, Record, Run, SNAP_PAD_PX,
    SlotRef, flags,
};
use kui_text::{
    DeclaredStyles, FontLibrary, GlyphKey, GlyphRasterizer, RasterImage, StyleId, SystemFonts,
    TextShaping, TextStyle,
};

const TUFFY: &[u8] = include_bytes!("../../kui-text/fonts/Tuffy.ttf");

fn plex_library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

fn tuffy_library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| {
        Arc::new(
            FontLibrary::builder()
                .system_fonts(SystemFonts::None)
                .font_data(TUFFY)
                .default_family("Tuffy")
                .build(),
        )
    }))
}

/// Drain `phases`, built on `library`, until `style`'s table lands, on the
/// load-proof worker wait (batch 35).
fn wait_for_numeric_table(library: &FontLibrary, phases: &mut Phases, style: StyleId) {
    let engine = phases.text_mut().expect("window has text");
    kui_text::testing::wait_for_numeric_worker(
        library,
        || {
            engine.drain_numeric();
            engine.numeric(style).map(|_| ())
        },
        "numeric table did not land",
    );
}

fn seg_spec(root: bool) -> MountSpec {
    MountSpec {
        reserve: RecordReserve::NONE.glyph_run(32),
        ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root,
        })
    }
}

struct NumericLeaf {
    value: Num,
    style: StyleId,
    at: [f32; 2],
    align: Align2,
    paint: Paint,
    fixed_size: Option<Size>,
}

impl NumericLeaf {
    fn new(value: Num, style: StyleId) -> Self {
        Self {
            value,
            style,
            at: [0.0, 0.0],
            align: Align2::LEFT_TOP,
            paint: Paint::slot(1),
            fixed_size: None,
        }
    }
}

impl Body for NumericLeaf {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(size) = self.fixed_size {
            return size;
        }
        let ts = cx.numeric(self.value, self.style);
        if let Some(y) = ts.first_baseline {
            cx.set_baseline(y);
        }
        ts.size
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.numeric(self.at, self.value, self.style, self.align, self.paint);
    }
}

struct TextLeaf {
    text: String,
    style: StyleId,
    at: [f32; 2],
    align: Align2,
    paint: Paint,
}

impl Body for TextLeaf {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let ts = cx.text(&self.text, self.style);
        if let Some(y) = ts.first_baseline {
            cx.set_baseline(y);
        }
        ts.size
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.text_str(self.at, &self.text, self.style, self.align, self.paint);
    }
}

/// A value in a slot of `figures` figures, drawn through
/// `PaintCx::text_str_in_slot` in a box `width` points wide, as `Label`
/// draws one: its room is the wider of its box and the zeros its Measure
/// placed; `fit` keeps what the verb returned.
struct SlotLeaf {
    text: String,
    figures: u8,
    style: StyleId,
    /// The box's width; `None` measures `text` (a box exactly its width).
    width: Option<f32>,
    fit: Arc<AtomicBool>,
    /// The slot's zeros, as Measure placed them.
    zeros: Cell<f32>,
}

impl SlotLeaf {
    fn new(text: &str, figures: u8, style: StyleId, width: Option<f32>) -> (Self, Arc<AtomicBool>) {
        let fit = Arc::new(AtomicBool::new(false));
        let leaf = Self {
            text: text.to_owned(),
            figures,
            style,
            width,
            fit: Arc::clone(&fit),
            zeros: Cell::new(0.0),
        };
        (leaf, fit)
    }
}

impl Body for SlotLeaf {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let zeros = "0".repeat(self.figures.into());
        let zeros = NumBuf::from_ascii(zeros.as_bytes()).expect("ASCII");
        self.zeros
            .set(cx.numeric(Num::from_buf(zeros), self.style).size.width);
        let size = match self.width {
            Some(width) => Size::new(width, 20.0),
            None => {
                let text = NumBuf::from_ascii(self.text.as_bytes()).expect("ASCII");
                cx.numeric(Num::from_buf(text), self.style).size
            }
        };
        cx.constraints().constrain(size)
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let room = cx.size().width.max(self.zeros.get());
        let fit = cx.text_str_in_slot(
            [0.0, 0.0],
            &self.text,
            self.style,
            room,
            Align2::LEFT_TOP,
            Paint::slot(1),
        );
        self.fit.store(fit, Ordering::Relaxed);
    }
}

/// Every glyph `node` drew this frame, over all its runs.
fn glyph_count(delta: &FrameDelta, node: NodeId) -> usize {
    delta
        .segments()
        .iter()
        .filter(|seg| seg.id.index() == node.index())
        .flat_map(|seg| delta.runs_of(seg))
        .filter_map(|run| delta.run_records::<GlyphRec>(run))
        .map(<[GlyphRec]>::len)
        .sum()
}

/// Container that measures children under tight/loose constraints and places
/// each at a fixed offset.
struct PlacedBox {
    child_constraints: Constraints,
    offset: [f32; 2],
    measure_children: bool,
}

impl Body for PlacedBox {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if self.measure_children {
            let mut child = cx.first_child();
            while let Some(id) = child {
                cx.measure(id, self.child_constraints);
                child = cx.next_sibling(id);
            }
        }
        cx.constraints().max
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        while let Some(id) = child {
            cx.place(id, self.offset[0], self.offset[1]);
            child = cx.next_sibling(id);
        }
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
        assert_eq!(generation, slot.generation(), "slot generation mismatch");
        GlyphKey::from_bits(bits.words()).expect("valid glyph key")
    }
}

fn segment_glyphs(delta: &FrameDelta, node: NodeId) -> Option<(Vec<GlyphRec>, [f32; 4], f32)> {
    let seg = delta
        .segments()
        .iter()
        .find(|s| s.id.index() == node.index())?;
    let runs = delta.runs_of(seg);
    assert_eq!(runs.len(), 1, "expected single glyph run");
    let run = &runs[0];
    // The numeric verb's table holds one face's figures, never a colour
    // face's (a colour face fails the numeric proof): its runs draw on the
    // plain glyph pipeline.
    assert_ne!(run.flags & Run::SLIM, 0, "a numeric run is slim");
    let glyphs = delta.run_records::<GlyphRec>(run)?.to_vec();
    Some((glyphs, run.bounds, run.pad))
}

fn foreign_style_id() -> StyleId {
    let mut styles = DeclaredStyles::new();
    let mut id = styles.declare(&TextStyle::default().font_size(12.0));
    for i in 1..64 {
        id = styles.declare(&TextStyle::default().font_size(12.0 + i as f32 * 0.25));
    }
    id
}

fn assert_numeric_matches_text_at(scale: f32, style: StyleId, styles: &DeclaredStyles, value: Num) {
    let text = value.format().as_str().to_owned();
    let mut num_phases = Phases::new(
        Config {
            nodes: 8,
            ..Config::default()
        }
        .with_text(TextConfig::new(plex_library(), styles.clone())),
        || {},
        (),
    );
    num_phases.set_viewport(800, 400, scale);
    wait_for_numeric_table(&plex_library(), &mut num_phases, style);
    let num_root = num_phases.root();
    let num_leaf = num_phases
        .lease()
        .mount(
            Some(num_root),
            At::End,
            seg_spec(false),
            NumericLeaf::new(value, style),
        )
        .unwrap();

    let mut txt_phases = Phases::new(
        Config {
            nodes: 8,
            ..Config::default()
        }
        .with_text(TextConfig::new(plex_library(), styles.clone())),
        || {},
        (),
    );
    txt_phases.set_viewport(800, 400, scale);
    let txt_root = txt_phases.root();
    let txt_leaf = txt_phases
        .lease()
        .mount(
            Some(txt_root),
            At::End,
            seg_spec(false),
            TextLeaf {
                text: text.clone(),
                style,
                at: [0.0, 0.0],
                align: Align2::LEFT_TOP,
                paint: Paint::slot(1),
            },
        )
        .unwrap();

    let shapes_before = num_phases.text().unwrap().shape_invocations();
    let mut num_delta = FrameDelta::new();
    num_phases.frame(true, &mut num_delta);
    assert_eq!(
        num_phases.text().unwrap().shape_invocations(),
        shapes_before,
        "scale {scale} {text:?}: zero shapes on numeric path"
    );

    let mut txt_delta = FrameDelta::new();
    txt_phases.frame(true, &mut txt_delta);

    assert_eq!(
        num_phases.rect(num_leaf),
        txt_phases.rect(txt_leaf),
        "scale {scale} {text:?}: measured rect matches unbounded text"
    );

    let mut num_slots = SlotMap::new();
    num_slots.apply(&num_delta);
    let mut txt_slots = SlotMap::new();
    txt_slots.apply(&txt_delta);

    let (num_glyphs, num_bounds, num_pad) = segment_glyphs(&num_delta, num_leaf).unwrap();
    let (txt_glyphs, txt_bounds, txt_pad) = segment_glyphs(&txt_delta, txt_leaf).unwrap();
    assert_eq!(num_pad, AA_PAD_PX + SNAP_PAD_PX);
    assert_eq!(num_pad, txt_pad);
    assert_eq!(num_glyphs.len(), txt_glyphs.len());

    // Every glyph's key, origin, color, row, and SNAP flag match bit-for-bit.
    for (num_rec, txt_rec) in num_glyphs.iter().zip(&txt_glyphs) {
        assert_eq!(
            num_slots.resolve(num_rec.slot),
            txt_slots.resolve(txt_rec.slot)
        );
        assert_eq!(num_rec.origin, txt_rec.origin);
        assert_eq!(num_rec.color(), txt_rec.color());
        assert_eq!(num_rec.row(), txt_rec.row());
        assert_eq!(num_rec.flags() & flags::SNAP, flags::SNAP);
        assert_eq!(num_rec.flags(), txt_rec.flags());
    }

    // Envelope bounds always contain the tight per-string ink bounds.
    assert!(
        num_bounds[0] <= txt_bounds[0],
        "{num_bounds:?} vs {txt_bounds:?}"
    );
    assert!(
        num_bounds[1] <= txt_bounds[1],
        "{num_bounds:?} vs {txt_bounds:?}"
    );
    assert!(
        num_bounds[2] >= txt_bounds[2],
        "{num_bounds:?} vs {txt_bounds:?}"
    );
    assert!(
        num_bounds[3] >= txt_bounds[3],
        "{num_bounds:?} vs {txt_bounds:?}"
    );
    assert_eq!(num_phases.recheck_paint(), []);
}

/// At `2.0x` and `1.5x` (above the 1x digit-pitch threshold), `MeasureCx::numeric`
/// and `PaintCx::numeric` match unbounded `MeasureCx::text` and `PaintCx::text_str`
/// bit-for-bit on size, baseline, glyph keys, and glyph positions — with zero
/// shapes on the numeric side.
#[test]
fn numeric_matches_unbounded_text_bit_for_bit_at_hidpi_scales() {
    let mut styles = DeclaredStyles::new();
    let regular = styles.declare(
        &TextStyle::default()
            .font_size(13.0)
            .max_lines(1)
            .shaping(TextShaping::Numeric),
    );
    let italic = styles.declare(
        &TextStyle::default()
            .font_size(13.0)
            .italic()
            .max_lines(1)
            .shaping(TextShaping::Numeric),
    );
    let samples = [
        Num::fixed(187.42, 2),
        Num::fixed(-1_234.56, 2).grouped(),
        Num::signed_percent(0.42, 2),
        Num::int(-98_765).grouped(),
    ];
    for scale in [1.5_f32, 2.0_f32] {
        for style in [regular, italic] {
            for value in samples {
                assert_numeric_matches_text_at(scale, style, &styles, value);
            }
        }
    }
}

/// A payee's name in another script, a Latin one and an amount in one
/// style stand on one row of pixels, as cells side by side in a table do:
/// the amount from the numeric table, the names shaped, the Arabic, the
/// Thai and the one with an emoji in faces of this Mac's.
#[test]
fn names_in_other_scripts_stand_on_an_amounts_row() {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    let library = LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans_over_host()));
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(
        &TextStyle::default()
            .font_size(13.0)
            .max_lines(1)
            .shaping(TextShaping::Numeric),
    );
    let names = [
        "Agnes",
        "\u{64a}\u{646}\u{627}\u{64a}\u{631}",
        "\u{e21}\u{e01}\u{e23}\u{e32}\u{e04}\u{e21}",
        "Lunch \u{1f600}",
    ];
    for scale in [1.0_f32, 1.5, 2.0] {
        let config = Config {
            nodes: 16,
            ..Config::default()
        };
        let text = TextConfig::new(Arc::clone(library), styles.clone());
        let mut phases = Phases::new(config.with_text(text), || {}, ());
        phases.set_viewport(800, 400, scale);
        wait_for_numeric_table(library, &mut phases, style);
        let root = phases.root();
        let amount = NumericLeaf::new(Num::fixed(187.42, 2), style);
        let mut lease = phases.lease();
        let amount = lease.mount(Some(root), At::End, seg_spec(false), amount);
        let amount = amount.expect("a mount");
        let names = names.map(|name| {
            let leaf = TextLeaf {
                text: name.to_owned(),
                style,
                at: [0.0, 0.0],
                align: Align2::LEFT_TOP,
                paint: Paint::slot(1),
            };
            let node = lease.mount(Some(root), At::End, seg_spec(false), leaf);
            (name, node.expect("a mount"))
        });
        let mut delta = FrameDelta::new();
        phases.frame(true, &mut delta);
        // The row most of a node's glyphs stand on: an Arabic face lifts or
        // drops a letter here and there from its baseline.
        let row = |node: NodeId| -> f32 {
            let segment = (delta.segments().iter())
                .find(|segment| segment.id.index() == node.index())
                .expect("it drew");
            let rows: Vec<f32> = (delta.runs_of(segment).iter())
                .filter_map(|run| delta.run_records::<GlyphRec>(run))
                .flatten()
                .map(|glyph| glyph.origin[1])
                .collect();
            let on = |row: f32| rows.iter().filter(|held| **held == row).count();
            let most = rows.iter().copied().max_by_key(|row| on(*row));
            let most = most.expect("it drew glyphs");
            assert!(2 * on(most) > rows.len(), "most of {rows:?} on one row");
            most
        };
        let amount = row(amount);
        for (name, node) in names {
            assert_eq!(row(node), amount, "{name:?} beside an amount at {scale}x");
        }
    }
}

/// At `scale = 1.0` and 13 px (`<= 24 px`), numeric placement snaps every digit
/// advance to whole device pixels (8 px for IBM Plex Sans 13 px vs 7.8 px
/// unrounded), puts every digit in subpixel bin 0 (a single slot/raster per
/// digit across all positions), keeps hinting enabled (F-305), and keeps
/// Measure and Paint widths identical.
#[test]
fn one_x_numeric_snaps_digit_pitch_and_uses_single_bin_per_digit() {
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(
        &TextStyle::default()
            .font_size(13.0)
            .max_lines(1)
            .shaping(TextShaping::Numeric),
    );
    let mut phases = Phases::new(
        Config {
            nodes: 8,
            ..Config::default()
        }
        .with_text(TextConfig::new(plex_library(), styles)),
        || {},
        (),
    );
    phases.set_viewport(800, 400, 1.0);
    wait_for_numeric_table(&plex_library(), &mut phases, style);
    let root = phases.root();
    let leaf = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(false),
            NumericLeaf::new(Num::int(1_234_567_890), style),
        )
        .unwrap();

    let shapes_before = phases.text().unwrap().shape_invocations();
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    assert_eq!(phases.text().unwrap().shape_invocations(), shapes_before);

    let mut slots = SlotMap::new();
    slots.apply(&delta);
    let (glyphs, _, _) = segment_glyphs(&delta, leaf).unwrap();
    assert_eq!(glyphs.len(), 10);

    // Adjacent digits have uniform 8.0 px integer pitch (13 * 0.6 = 7.8 -> 8).
    let xs: Vec<f32> = glyphs.iter().map(|g| g.origin[0]).collect();
    for pair in xs.windows(2) {
        assert_eq!(
            pair[1] - pair[0],
            8.0,
            "1x uniform 8 px digit pitch: {xs:?}"
        );
    }
    // Measured width equals 10 * 8 = 80.0 pt.
    let rect = phases.rect(leaf).unwrap();
    assert_eq!(rect[2], 80.0);

    // Every digit uses x_bin == 0 and has hinting enabled at 1x <= 24 px
    // (raster flags bits 4..12 of word 3 are 0 for upright hinted glyphs).
    for g in &glyphs {
        let key = slots.resolve(g.slot);
        assert_eq!(key.x_bin(), 0, "1x snapped pitch must land on x_bin 0");
        let raster_flags = (key.to_bits()[3] >> 4) & 0xff;
        assert_eq!(
            raster_flags, 0,
            "1x <= 24 px upright numeric must keep hinting enabled (flags == 0)"
        );
    }

    // Repainting "0987654321" (same 10 digits in reversed positions) assigns 0
    // new slots because every digit already has its single bin-0 slot!
    let slots_before = phases.slot_stats().unwrap().assigned;
    assert_eq!(slots_before, 10, "exactly 1 slot per digit");
    {
        let mut lease = phases.lease();
        lease.body_mut::<NumericLeaf>(leaf).unwrap().value =
            Num::from_buf(NumBuf::from_ascii(b"0987654321").unwrap());
        lease.dirty(leaf, kui_core::node::LaneBits::from_bits(1 << PAINT));
    }
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        phases.slot_stats().unwrap().assigned,
        slots_before,
        "reordered digits reuse the exact same 10 bin-0 slots"
    );
    assert_eq!(phases.recheck_paint(), []);
}

/// Cycling 500 brand-new prices through `MeasureCx::numeric` and
/// `PaintCx::numeric` shapes zero times, assigns zero new slots once digits are
/// warm, keeps bit-exact identical run bounds across equal-width digit changes
/// (`same_shape`), and cuts off equal values with zero segment writes.
#[test]
fn ticking_prices_shape_nothing_keep_stable_bounds_and_cut_off_equals() {
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(
        &TextStyle::default()
            .font_size(13.0)
            .max_lines(1)
            .shaping(TextShaping::Numeric),
    );
    let mut phases = Phases::new(
        Config {
            nodes: 8,
            ..Config::default()
        }
        .with_text(TextConfig::new(plex_library(), styles)),
        || {},
        (),
    );
    phases.set_viewport(800, 400, 2.0);
    wait_for_numeric_table(&plex_library(), &mut phases, style);
    let root = phases.root();
    let leaf = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(false),
            NumericLeaf::new(Num::fixed(123.45, 2), style),
        )
        .unwrap();

    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);

    // Warm all 10 digits across every digit position of `XXX.XX`.
    for d in 0..10_u8 {
        let ch = b'0' + d;
        let warm = NumBuf::from_ascii(&[ch, ch, ch, b'.', ch, ch]).unwrap();
        {
            let mut lease = phases.lease();
            lease.body_mut::<NumericLeaf>(leaf).unwrap().value = Num::from_buf(warm);
            lease.dirty(
                leaf,
                kui_core::node::LaneBits::from_bits((1 << MEASURE) | (1 << PAINT)),
            );
        }
        delta.reset();
        phases.frame(false, &mut delta);
    }

    let shapes_before = phases.text().unwrap().shape_invocations();
    let slots_before = phases.slot_stats().unwrap().assigned;
    let mut first_bounds: Option<[f32; 4]> = None;

    for tick in 0..500_u32 {
        let price = 100.00 + f64::from(tick) * 0.01;
        {
            let mut lease = phases.lease();
            lease.body_mut::<NumericLeaf>(leaf).unwrap().value = Num::fixed(price, 2);
            lease.dirty(
                leaf,
                kui_core::node::LaneBits::from_bits((1 << MEASURE) | (1 << PAINT)),
            );
        }
        delta.reset();
        let frame = phases.frame(false, &mut delta);
        assert!(frame.shown, "changed price must publish");
        let (glyphs, bounds, pad) = segment_glyphs(&delta, leaf).unwrap();
        assert_eq!(glyphs.len(), 6);
        assert_eq!(pad, AA_PAD_PX + SNAP_PAD_PX);
        match first_bounds {
            None => first_bounds = Some(bounds),
            Some(expected) => assert_eq!(
                bounds, expected,
                "tick {tick} ({price:.2}): equal-width digit tick must keep identical bounds"
            ),
        }
    }

    assert_eq!(
        phases.text().unwrap().shape_invocations(),
        shapes_before,
        "500 brand-new prices must trigger 0 shapes"
    );
    assert_eq!(
        phases.slot_stats().unwrap().assigned,
        slots_before,
        "500 brand-new prices must assign 0 new slots once warm"
    );

    // Equal value re-paint is cut off cleanly (0 writes, frame.shown == false).
    let writes_before = phases.paint_stats().writes;
    {
        let mut lease = phases.lease();
        lease.dirty(leaf, kui_core::node::LaneBits::from_bits(1 << PAINT));
    }
    delta.reset();
    let frame = phases.frame(false, &mut delta);
    assert!(!frame.shown, "equal numeric value must cut off");
    assert_eq!(phases.paint_stats().writes, writes_before);
    assert_eq!(phases.recheck_paint(), []);

    // A FULL replay republishes the run with its class: still slim.
    let mut replay = FrameDelta::new();
    phases.replay(&mut replay);
    assert!(replay.flags.contains(DeltaFlags::FULL));
    let (glyphs, bounds, _) = segment_glyphs(&replay, leaf).expect("the replayed segment");
    assert_eq!((glyphs.len(), Some(bounds)), (6, first_bounds));
}

/// Real `GlyphRasterizer` check: every rasterized pixel of every numeric glyph
/// sits strictly inside the emitted run's bounds across upright, italic,
/// tight `line_height = 0.8`, hinted `1.0x`, and unhinted `2.0x`.
#[test]
fn numeric_bounds_contain_every_rasterized_pixel_across_styles_and_scales() {
    let mut styles = DeclaredStyles::new();
    let upright = styles.declare(
        &TextStyle::default()
            .font_size(14.0)
            .max_lines(1)
            .shaping(TextShaping::Numeric),
    );
    let italic = styles.declare(
        &TextStyle::default()
            .font_size(14.0)
            .italic()
            .max_lines(1)
            .shaping(TextShaping::Numeric),
    );
    let tight = styles.declare(
        &TextStyle::default()
            .font_size(14.0)
            .line_height(0.8)
            .max_lines(1)
            .shaping(TextShaping::Numeric),
    );

    let mut faces = plex_library().raster_faces();
    let mut raster = GlyphRasterizer::new();
    let mut img = RasterImage::new();

    for scale in [1.0_f32, 1.5_f32, 2.0_f32] {
        for style in [upright, italic, tight] {
            let mut phases = Phases::new(
                Config {
                    nodes: 8,
                    ..Config::default()
                }
                .with_text(TextConfig::new(plex_library(), styles.clone())),
                || {},
                (),
            );
            phases.set_viewport(800, 400, scale);
            wait_for_numeric_table(&plex_library(), &mut phases, style);
            let root = phases.root();
            let leaf = phases
                .lease()
                .mount(
                    Some(root),
                    At::End,
                    seg_spec(false),
                    NumericLeaf::new(Num::signed_percent(-1_234_567.89, 2).grouped(), style),
                )
                .unwrap();

            let mut delta = FrameDelta::new();
            phases.frame(true, &mut delta);
            let mut slots = SlotMap::new();
            slots.apply(&delta);
            let (glyphs, bounds, pad) = segment_glyphs(&delta, leaf).unwrap();
            assert_eq!(pad, AA_PAD_PX + SNAP_PAD_PX);

            let mut inked = 0_usize;
            for glyph in &glyphs {
                let key = slots.resolve(glyph.slot);
                if !faces.rasterize(key, &mut raster, &mut img).unwrap() {
                    continue;
                }
                let [w, h] = img.size();
                if w == 0 || h == 0 {
                    continue;
                }
                inked += 1;
                let [off_x, off_y] = img.offset();
                let gx = (glyph.origin[0] * scale).round();
                let gy = (glyph.origin[1] * scale).round();
                let left = (gx + off_x as f32) / scale;
                let top = (gy + off_y as f32) / scale;
                let right = (gx + off_x as f32 + w as f32) / scale;
                let bottom = (gy + off_y as f32 + h as f32) / scale;
                assert!(
                    left >= bounds[0] - 1e-4
                        && top >= bounds[1] - 1e-4
                        && right <= bounds[2] + 1e-4
                        && bottom <= bounds[3] + 1e-4,
                    "scale {scale}: rastered [{left}, {top}, {right}, {bottom}] outside {bounds:?}"
                );
            }
            assert!(inked > 0, "expected rastered glyphs");
        }
    }
}

/// All 9 `Align2` anchors (including negative coordinates and odd-pixel parity)
/// snap the numeric run origin onto whole device pixels and match `text_str` at
/// `2.0x`, and non-root movement keeps slots intact while re-anchoring cleanly.
#[test]
fn numeric_alignment_and_nonroot_offset_anchor_on_whole_device_pixels() {
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(
        &TextStyle::default()
            .font_size(13.0)
            .max_lines(1)
            .shaping(TextShaping::Numeric),
    );
    let aligns = [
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

    for align in aligns {
        for at in [[-10.25_f32, -4.75], [33.5, 19.0]] {
            let mut num_phases = Phases::new(
                Config {
                    nodes: 8,
                    ..Config::default()
                }
                .with_text(TextConfig::new(plex_library(), styles.clone())),
                || {},
                (),
            );
            num_phases.set_viewport(800, 400, 2.0);
            wait_for_numeric_table(&plex_library(), &mut num_phases, style);
            let root = num_phases.root();
            let holder = num_phases
                .lease()
                .mount(
                    Some(root),
                    At::End,
                    MountSpec::new(NodeKind::new(2)),
                    PlacedBox {
                        child_constraints: Constraints::loose(Size::new(200.0, 100.0)),
                        offset: [11.5, 7.5],
                        measure_children: true,
                    },
                )
                .unwrap();
            let mut leaf_body = NumericLeaf::new(Num::fixed(187.42, 2), style);
            leaf_body.at = at;
            leaf_body.align = align;
            let num_leaf = num_phases
                .lease()
                .mount(Some(holder), At::End, seg_spec(false), leaf_body)
                .unwrap();

            let mut txt_phases = Phases::new(
                Config {
                    nodes: 8,
                    ..Config::default()
                }
                .with_text(TextConfig::new(plex_library(), styles.clone())),
                || {},
                (),
            );
            txt_phases.set_viewport(800, 400, 2.0);
            let txt_root = txt_phases.root();
            let txt_holder = txt_phases
                .lease()
                .mount(
                    Some(txt_root),
                    At::End,
                    MountSpec::new(NodeKind::new(2)),
                    PlacedBox {
                        child_constraints: Constraints::loose(Size::new(200.0, 100.0)),
                        offset: [11.5, 7.5],
                        measure_children: true,
                    },
                )
                .unwrap();
            let txt_leaf = txt_phases
                .lease()
                .mount(
                    Some(txt_holder),
                    At::End,
                    seg_spec(false),
                    TextLeaf {
                        text: "187.42".to_owned(),
                        style,
                        at,
                        align,
                        paint: Paint::slot(1),
                    },
                )
                .unwrap();

            let mut num_delta = FrameDelta::new();
            num_phases.frame(true, &mut num_delta);
            let mut txt_delta = FrameDelta::new();
            txt_phases.frame(true, &mut txt_delta);

            let (num_glyphs, _, _) = segment_glyphs(&num_delta, num_leaf).unwrap();
            let (txt_glyphs, _, _) = segment_glyphs(&txt_delta, txt_leaf).unwrap();
            assert_eq!(num_glyphs.len(), txt_glyphs.len());
            for (num_rec, txt_rec) in num_glyphs.iter().zip(&txt_glyphs) {
                assert_eq!(num_rec.origin, txt_rec.origin, "{align:?} at {at:?}");
                assert_eq!(
                    (num_rec.origin[0] * 2.0).fract(),
                    0.0,
                    "whole device pixel x"
                );
                assert_eq!(
                    (num_rec.origin[1] * 2.0).fract(),
                    0.0,
                    "whole device pixel y"
                );
            }
            assert_eq!(num_phases.recheck_paint(), []);
        }
    }
}

/// Fallbacks never panic and always shape unbounded (`max_width = None`) for
/// non-numeric styles (even under tight ellipsis constraints) and `morx`-rejected
/// faces (Tuffy).
#[test]
fn numeric_fallbacks_shape_unbounded_for_non_numeric_and_morx_faces() {
    let mut styles = DeclaredStyles::new();
    let advanced = styles.declare(&TextStyle::default().font_size(13.0).single_line());

    // 1. Non-numeric single_line() ellipsis style under a tiny 12 pt max width:
    //    `numeric` MUST fall back to unbounded (`None`), NOT truncate to "...".
    {
        let mut phases = Phases::new(
            Config {
                nodes: 8,
                ..Config::default()
            }
            .with_text(TextConfig::new(plex_library(), styles)),
            || {},
            (),
        );
        phases.set_viewport(400, 200, 2.0);
        let root = phases.root();
        let box_id = phases
            .lease()
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(2)),
                PlacedBox {
                    child_constraints: Constraints::loose(Size::new(12.0, 40.0)),
                    offset: [0.0, 0.0],
                    measure_children: true,
                },
            )
            .unwrap();
        let leaf = phases
            .lease()
            .mount(
                Some(box_id),
                At::End,
                seg_spec(false),
                NumericLeaf::new(Num::fixed(187.42, 2), advanced),
            )
            .unwrap();
        let mut delta = FrameDelta::new();
        phases.frame(true, &mut delta);
        let (glyphs, _, _) = segment_glyphs(&delta, leaf).unwrap();
        assert_eq!(glyphs.len(), 6, "unbounded fallback must not ellipsize");
        assert_eq!(phases.recheck_paint(), []);
    }

    // 2. `morx`-rejected face (Tuffy): proof lands with `accepted == 0`, falls
    //    back cleanly to unbounded shape with 0 panics.
    {
        let mut tuffy_styles = DeclaredStyles::new();
        let tuffy_num = tuffy_styles.declare(
            &TextStyle::default()
                .font_family("Tuffy")
                .font_size(13.0)
                .max_lines(1)
                .shaping(TextShaping::Numeric),
        );
        let mut phases = Phases::new(
            Config {
                nodes: 8,
                ..Config::default()
            }
            .with_text(TextConfig::new(tuffy_library(), tuffy_styles)),
            || {},
            (),
        );
        phases.set_viewport(400, 200, 2.0);
        wait_for_numeric_table(&tuffy_library(), &mut phases, tuffy_num);
        assert_eq!(
            phases.text().unwrap().numeric(tuffy_num).unwrap().accepted,
            0,
            "Tuffy carries morx and rejects whole"
        );
        let root = phases.root();
        let leaf = phases
            .lease()
            .mount(
                Some(root),
                At::End,
                seg_spec(false),
                NumericLeaf::new(Num::fixed(42.50, 2), tuffy_num),
            )
            .unwrap();
        let mut delta = FrameDelta::new();
        phases.frame(true, &mut delta);
        assert_eq!(segment_glyphs(&delta, leaf).unwrap().0.len(), 5);
        assert_eq!(phases.recheck_paint(), []);
    }
}

/// `text_str_in_slot` fits a figure the table places by its width, in an
/// ellipsizing style, at 1x (whole-pixel pitch) and 2x: `n` zeros fit a
/// slot of `n` in a box narrower than them (drawn whole, past the box), so
/// the slot's width is the one its zeros place at; a `.` more passes the
/// slot and draws nothing (`false`), and draws in a box wide enough for it.
/// A text the table does not place draws, whatever its width (`true`): its
/// caller's count of characters decides.
#[test]
fn a_slot_fits_a_table_figure_by_its_width() {
    let mut styles = DeclaredStyles::new();
    let numeric = styles.declare(&TextStyle::default().font_size(14.0).numeric().single_line());
    for scale in [1.0, 2.0] {
        let mut phases = Phases::new(
            Config {
                nodes: 64,
                ..Config::default()
            }
            .with_text(TextConfig::new(plex_library(), styles.clone())),
            || {},
            (),
        );
        phases.set_viewport(800, 200, scale);
        wait_for_numeric_table(&plex_library(), &mut phases, numeric);
        let root = phases.root();
        let mut leaves = Vec::new();
        for n in [1_u8, 4, 8, 47] {
            let zeros = "0".repeat(n.into());
            let figures = usize::from(n);
            for (text, width, drawn) in [
                (zeros.clone(), 1.0, Some(figures)),
                (format!("{zeros}."), 1.0, None),
                (format!("{zeros}."), 600.0, Some(figures + 1)),
                ("WWWW".to_owned(), 1.0, Some(4)),
            ] {
                let (leaf, fit) = SlotLeaf::new(&text, n, numeric, Some(width));
                let node = phases
                    .lease()
                    .mount(Some(root), At::End, seg_spec(false), leaf)
                    .unwrap();
                leaves.push((node, fit, text, width, drawn));
            }
        }
        let mut delta = FrameDelta::new();
        phases.frame(true, &mut delta);
        for (node, fit, text, width, drawn) in &leaves {
            let what = format!("{text:?} in a {width} pt box at {scale}x");
            assert_eq!(fit.load(Ordering::Relaxed), drawn.is_some(), "{what}");
            assert_eq!(glyph_count(&delta, *node), drawn.unwrap_or(0), "{what}");
        }
        assert_eq!(phases.recheck_paint(), []);
    }
}

/// A figure in a box exactly its own width fits, at fractional scales too:
/// `000.` in a slot of three, wider than the three zeros, in a box its
/// Measure made from the same table placement. The box comes back from
/// points to whole pixels, so it is no narrower than the figure:
/// `0.000.000` at 1.75x places at 117 px, and its box comes back as
/// 116.99999 px, so only the room's rounding fits it.
#[test]
fn a_slot_fits_a_figure_in_a_box_of_its_own_width() {
    let mut styles = DeclaredStyles::new();
    let numeric = styles.declare(&TextStyle::default().font_size(14.0).numeric().single_line());
    for scale in [1.25, 1.5, 1.75, 3.0] {
        let mut phases = Phases::new(
            Config {
                nodes: 16,
                ..Config::default()
            }
            .with_text(TextConfig::new(plex_library(), styles.clone())),
            || {},
            (),
        );
        phases.set_viewport(800, 200, scale);
        wait_for_numeric_table(&plex_library(), &mut phases, numeric);
        let root = phases.root();
        let leaves: Vec<_> = ["000.", "0.000", "-000", "0.000.000"]
            .into_iter()
            .map(|text| {
                let (leaf, fit) = SlotLeaf::new(text, 3, numeric, None);
                let node = phases
                    .lease()
                    .mount(Some(root), At::End, seg_spec(false), leaf)
                    .unwrap();
                (node, fit, text)
            })
            .collect();
        let mut delta = FrameDelta::new();
        phases.frame(true, &mut delta);
        for (node, fit, text) in &leaves {
            let what = format!("{text:?} in a box of its width at {scale}x");
            assert!(fit.load(Ordering::Relaxed), "{what}");
            assert_eq!(glyph_count(&delta, *node), text.len(), "{what}");
        }
        assert_eq!(phases.recheck_paint(), []);
    }
}

/// One node as wide as its window that draws two slots, each in the room of five
/// zeros its Measure placed, as a row of cells in one custom body does.
struct RowLeaf {
    style: StyleId,
    zeros: Cell<f32>,
    fits: Arc<[AtomicBool; 2]>,
}

impl Body for RowLeaf {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let zeros = NumBuf::from_ascii(b"00000").expect("ASCII");
        self.zeros
            .set(cx.numeric(Num::from_buf(zeros), self.style).size.width);
        cx.constraints().constrain(Size::new(800.0, 20.0))
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let room = self.zeros.get();
        for (fit, (x, text)) in self.fits.iter().zip([(0.0, "+1234"), (100.0, "+123%")]) {
            let drawn = cx.text_str_in_slot(
                [x, 0.0],
                text,
                self.style,
                room,
                Align2::LEFT_TOP,
                Paint::slot(1),
            );
            fit.store(drawn, Ordering::Relaxed);
        }
    }
}

/// A slot's room is the one its caller passes, never the node's box: in a
/// node 800 pixels wide, two slots of five zeros each, `+1234` fits its
/// slot, and `+123%`, as many characters but wider (a `%` is wider than a
/// figure), draws nothing (`false`), at 1x and 2x.
#[test]
fn a_slot_fits_its_own_room_not_the_nodes_box() {
    let mut styles = DeclaredStyles::new();
    let numeric = styles.declare(&TextStyle::default().font_size(14.0).numeric().single_line());
    for scale in [1.0, 2.0] {
        let mut phases = Phases::new(
            Config {
                nodes: 16,
                ..Config::default()
            }
            .with_text(TextConfig::new(plex_library(), styles.clone())),
            || {},
            (),
        );
        phases.set_viewport(800, 200, scale);
        wait_for_numeric_table(&plex_library(), &mut phases, numeric);
        let root = phases.root();
        let fits = Arc::new([AtomicBool::new(false), AtomicBool::new(true)]);
        let leaf = RowLeaf {
            style: numeric,
            zeros: Cell::new(0.0),
            fits: Arc::clone(&fits),
        };
        let node = phases
            .lease()
            .mount(Some(root), At::End, seg_spec(false), leaf)
            .unwrap();
        let mut delta = FrameDelta::new();
        phases.frame(true, &mut delta);
        let at = format!("at {scale}x");
        let width = phases.rect(node).expect("mounted")[2];
        assert_eq!(width, 800.0 / scale, "the window's width {at}");
        let drawn = fits.each_ref().map(|fit| fit.load(Ordering::Relaxed));
        assert_eq!(drawn, [true, false], "+1234 and +123% {at}");
        assert_eq!(glyph_count(&delta, node), 5, "+1234's figures alone {at}");
        assert_eq!(phases.recheck_paint(), []);
    }
}

/// Wrapping numeric styles and rejected bytes (`"USD 100"`) fall back cleanly
/// to unbounded shaping, while blank space-only buffers and unmeasured nodes
/// draw nothing.
#[test]
fn numeric_wrapping_rejected_byte_blank_and_unmeasured_behave_cleanly() {
    let mut styles = DeclaredStyles::new();
    let wrapping_numeric = styles.declare(
        &TextStyle::default()
            .font_size(13.0)
            .shaping(TextShaping::Numeric), // max_lines = 0 (wrapping)
    );
    let good_numeric = styles.declare(
        &TextStyle::default()
            .font_size(13.0)
            .max_lines(1)
            .shaping(TextShaping::Numeric),
    );

    let mut phases = Phases::new(
        Config {
            nodes: 16,
            ..Config::default()
        }
        .with_text(TextConfig::new(plex_library(), styles)),
        || {},
        (),
    );
    phases.set_viewport(400, 200, 2.0);
    wait_for_numeric_table(&plex_library(), &mut phases, good_numeric);
    let root = phases.root();
    let wrapping_leaf = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(false),
            NumericLeaf::new(Num::fixed(12.34, 2), wrapping_numeric),
        )
        .unwrap();
    let rejected_leaf = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(false),
            NumericLeaf::new(
                Num::from_buf(NumBuf::from_ascii(b"USD 100").unwrap()),
                good_numeric,
            ),
        )
        .unwrap();
    let blank_leaf = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(false),
            NumericLeaf::new(
                Num::from_buf(NumBuf::from_ascii(b"   ").unwrap()),
                good_numeric,
            ),
        )
        .unwrap();
    let unmeasured_holder = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(2)),
            PlacedBox {
                child_constraints: Constraints::loose(Size::new(200.0, 40.0)),
                offset: [0.0, 0.0],
                measure_children: false,
            },
        )
        .unwrap();
    let unmeasured_leaf = phases
        .lease()
        .mount(
            Some(unmeasured_holder),
            At::End,
            seg_spec(false),
            NumericLeaf::new(Num::fixed(99.99, 2), good_numeric),
        )
        .unwrap();

    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    assert_eq!(segment_glyphs(&delta, wrapping_leaf).unwrap().0.len(), 5);
    assert_eq!(segment_glyphs(&delta, rejected_leaf).unwrap().0.len(), 7);
    assert!(segment_glyphs(&delta, blank_leaf).is_none());
    assert!(segment_glyphs(&delta, unmeasured_leaf).is_none());
    assert_eq!(phases.recheck_paint(), []);
}

/// `F-398` scale change `2.0x -> 1.0x -> 2.0x` on numeric cells:
/// - `SLOTS_RESET` fires in the same frame at each scale transition;
/// - zero shapes are invoked across all scale transitions once the numeric
///   table has landed;
/// - `1.0x` switches cleanly to 8 px whole-pixel digit pitch (`x_bin == 0`);
/// - returning to `2.0x` matches the initial `2.0x` glyph keys, origins, bounds,
///   and rect bit-for-bit.
#[test]
fn f398_numeric_scale_two_to_one_to_two_rekeys_same_frame_with_zero_shapes() {
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(
        &TextStyle::default()
            .font_size(13.0)
            .max_lines(1)
            .shaping(TextShaping::Numeric),
    );
    let mut phases = Phases::new(
        Config {
            nodes: 8,
            ..Config::default()
        }
        .with_text(TextConfig::new(plex_library(), styles)),
        || {},
        (),
    );
    phases.set_viewport(800, 400, 2.0);
    wait_for_numeric_table(&plex_library(), &mut phases, style);
    let root = phases.root();
    let leaf = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(false),
            NumericLeaf::new(Num::fixed(187.42, 2), style),
        )
        .unwrap();

    let shapes_before = phases.text().unwrap().shape_invocations();
    let mut slots = SlotMap::new();

    // Initial 2.0x
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    slots.apply(&delta);
    let initial_rect = phases.rect(leaf).unwrap();
    let (initial_glyphs, initial_bounds, _) = segment_glyphs(&delta, leaf).unwrap();
    let initial_keys: Vec<(GlyphKey, [f32; 2])> = initial_glyphs
        .iter()
        .map(|g| (slots.resolve(g.slot), g.origin))
        .collect();
    assert!(initial_glyphs.iter().all(|g| g.slot.generation() == 1));

    // Scale 2.0x -> 1.0x: same-frame SLOTS_RESET, gen 2, 1x snapped pitch (x_bin == 0).
    phases.set_viewport(400, 200, 1.0);
    delta.reset();
    let down = phases.frame(false, &mut delta);
    assert!(down.shown);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    slots.apply(&delta);
    let (scaled_glyphs, _, _) = segment_glyphs(&delta, leaf).unwrap();
    assert!(scaled_glyphs.iter().all(|g| g.slot.generation() == 2));
    for g in &scaled_glyphs {
        assert_eq!(slots.resolve(g.slot).x_bin(), 0);
    }
    assert_eq!(phases.recheck_paint(), []);

    // Scale 1.0x -> 2.0x: same-frame SLOTS_RESET, gen 3, bit-exact return to initial 2.0x.
    phases.set_viewport(800, 400, 2.0);
    delta.reset();
    let back = phases.frame(false, &mut delta);
    assert!(back.shown);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    slots.apply(&delta);
    let returned_rect = phases.rect(leaf).unwrap();
    let (returned_glyphs, returned_bounds, _) = segment_glyphs(&delta, leaf).unwrap();
    let returned_keys: Vec<(GlyphKey, [f32; 2])> = returned_glyphs
        .iter()
        .map(|g| (slots.resolve(g.slot), g.origin))
        .collect();
    assert!(returned_glyphs.iter().all(|g| g.slot.generation() == 3));
    assert_eq!(returned_rect, initial_rect);
    assert_eq!(returned_bounds, initial_bounds);
    assert_eq!(returned_keys, initial_keys);
    assert_eq!(
        phases.text().unwrap().shape_invocations(),
        shapes_before,
        "2x -> 1x -> 2x numeric transitions invoke 0 shapes"
    );
    assert_eq!(phases.recheck_paint(), []);
}

kui_core::state! {
    struct MemoPriceState {
        raw: kui_core::cells::Local<f64>,
        shown: Memo<NumBuf>,
    }
}

fn memo_price(rd: &Rd<'_, lane::Memo>, st: StateId<MemoPriceState>) -> NumBuf {
    Num::fixed(*rd.local(&rd.state(st).raw), 2).format()
}

struct MemoPriceLeaf {
    st: StateId<MemoPriceState>,
    style: StyleId,
}

impl Body for MemoPriceLeaf {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let shown = *rd.memo(&rd.state(self.st).shown);
        cx.numeric(Num::from_buf(shown), self.style).size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let shown = *rd.memo(&rd.state(self.st).shown);
        cx.numeric(
            [0.0, 0.0],
            Num::from_buf(shown),
            self.style,
            Align2::LEFT_TOP,
            Paint::slot(1),
        );
    }
}

/// `Memo<NumBuf>` backdates sub-precision ticks so neither Measure nor Paint
/// runs; crossing the displayed cent runs Paint with 0 shapes.
#[test]
fn memo_num_buf_backdates_sub_precision_ticks() {
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(
        &TextStyle::default()
            .font_size(13.0)
            .max_lines(1)
            .shaping(TextShaping::Numeric),
    );
    let mut phases = Phases::new(
        Config {
            nodes: 8,
            ..Config::default()
        }
        .with_text(TextConfig::new(plex_library(), styles)),
        || {},
        (),
    );
    phases.set_viewport(400, 200, 2.0);
    wait_for_numeric_table(&plex_library(), &mut phases, style);
    let st = {
        let mut lease = phases.lease();
        let st = lease.insert_state(|cx| MemoPriceState {
            raw: cx.local(187.4201),
            shown: cx.memo(memo_price),
        });
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                seg_spec(false),
                MemoPriceLeaf { st, style },
            )
            .unwrap();
        st
    };

    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);

    let shapes_before = phases.text().unwrap().shape_invocations();

    // Sub-cent move: 187.4201 -> 187.4249 still formats as "187.42" -> backdates!
    phases
        .lease()
        .update(st, |s, marks| s.raw.set(marks, 187.4249));
    let visits_before = phases.visits();
    delta.reset();
    let frame = phases.frame(false, &mut delta);
    let visits = phases.visits().since(visits_before);
    assert!(!frame.shown);
    assert_eq!(
        (visits.lane(MEASURE), visits.lane(PLACE), visits.lane(PAINT)),
        (0, 0, 0)
    );

    // Cross cent: 187.4249 -> 187.4260 formats as "187.43" -> runs Measure (same size -> 0 Place) + Paint with 0 shapes!
    phases
        .lease()
        .update(st, |s, marks| s.raw.set(marks, 187.4260));
    let visits_before = phases.visits();
    delta.reset();
    let frame = phases.frame(false, &mut delta);
    let visits = phases.visits().since(visits_before);
    assert!(frame.shown);
    assert_eq!(
        (visits.lane(MEASURE), visits.lane(PLACE), visits.lane(PAINT)),
        (1, 0, 1)
    );
    assert_eq!(phases.text().unwrap().shape_invocations(), shapes_before);
    assert_eq!(phases.recheck_paint(), []);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "no text engine")]
fn textless_numeric_panics_in_debug() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(400, 200, 1.0);
    let root = phases.root();
    let mut leaf = NumericLeaf::new(Num::fixed(1.23, 2), foreign_style_id());
    leaf.fixed_size = Some(Size::new(50.0, 20.0));
    phases
        .lease()
        .mount(Some(root), At::End, seg_spec(false), leaf)
        .unwrap();
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
}

#[cfg(not(debug_assertions))]
#[test]
fn textless_numeric_counts_and_draws_nothing_in_release() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(400, 200, 1.0);
    let root = phases.root();
    let leaf = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(false),
            NumericLeaf::new(Num::fixed(1.23, 2), foreign_style_id()),
        )
        .unwrap();
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    assert_eq!(phases.textless_measures(), 1);
    assert_eq!(phases.textless_paints(), 1);
    assert!(segment_glyphs(&delta, leaf).is_none());
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "does not know")]
fn unknown_style_numeric_panics_in_debug() {
    let mut styles = DeclaredStyles::new();
    let _known = styles.declare(&TextStyle::default().font_size(13.0));
    let mut phases = Phases::new(
        Config {
            nodes: 8,
            ..Config::default()
        }
        .with_text(TextConfig::new(plex_library(), styles)),
        || {},
        (),
    );
    phases.set_viewport(400, 200, 1.0);
    let root = phases.root();
    let mut leaf = NumericLeaf::new(Num::fixed(1.23, 2), foreign_style_id());
    leaf.fixed_size = Some(Size::new(50.0, 20.0));
    phases
        .lease()
        .mount(Some(root), At::End, seg_spec(false), leaf)
        .unwrap();
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
}

#[cfg(not(debug_assertions))]
#[test]
fn unknown_style_numeric_counts_and_draws_nothing_in_release() {
    let mut styles = DeclaredStyles::new();
    let _known = styles.declare(&TextStyle::default().font_size(13.0));
    let mut phases = Phases::new(
        Config {
            nodes: 8,
            ..Config::default()
        }
        .with_text(TextConfig::new(plex_library(), styles)),
        || {},
        (),
    );
    phases.set_viewport(400, 200, 1.0);
    let root = phases.root();
    let leaf = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            seg_spec(false),
            NumericLeaf::new(Num::fixed(1.23, 2), foreign_style_id()),
        )
        .unwrap();
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    assert_eq!(phases.text().unwrap().unknown_styles(), 2);
    assert!(segment_glyphs(&delta, leaf).is_none());
}
