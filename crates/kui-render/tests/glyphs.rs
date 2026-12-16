//! The glyph kind: coverage rasters from the device's glyph heap, placed
//! by each window's slot table, judged against the oracle at 1x and 2x and
//! on transformed rows; RGBA rasters drawn by the colour pipeline as the
//! oracle draws them (clipped, faded, under any paint), blank on the plain
//! one, both pipelines' coverage alike, the list split between them, the
//! shader's checks on forged entries, a full heap of them and the RGBA
//! budget's eviction order; generations, a full
//! heap, the SKIP contract, two windows on one atlas, clips, opacity,
//! damage (a slot overwrite, a new glyph, a late landing, a run's stored
//! bounds, a zoomed move), the device grid, an unsnapped glyph's whole
//! pixel, idle frames, a lost slot table, a slots reset, a scale change, a
//! lost device, and a raster written on another thread while a window
//! draws. Needs the Metal adapter; never skipped.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use common::{
    CLIPS, Clip, Rng, assert_cut, clip_rows, clip_targets, differing, read_image, to_rgba,
};
use kui_oracle::{GlyphSlot, Glyphs, Item, OracleTolerance, Scene};
use kui_records::{
    DashEntry, DeltaFlags, EffectRec, FrameDelta, GLYPH_SLOTS, GlyphKeyBits, GlyphRec, Layer,
    Paint, PaletteEntry, PropId, QuadRec, RowIndex, RowKind, RowLocal, SegmentHeader, SegmentId,
    SlotFormat, SlotRef, flags,
};
use kui_render::{
    DeviceOptions, DeviceShared, EncodeMode, FrameReport, GlyphRaster, GlyphUnplaced, Outcome,
    RetainedTarget, UploadRoute, WindowConfig, WindowRenderer,
};
use kui_types::Color;

/// Keys no other test of this binary uses: each test takes a tag for its
/// keys' second word, so tests on the shared device never share an entry.
fn tag() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn key(tag: u32, n: u32) -> GlyphKeyBits {
    GlyphKeyBits::from_words([n, tag, 0x6c79_7067, 0])
}

/// A raster: its size, bearing, format and texels.
#[derive(Clone)]
struct Raster {
    size: [u16; 2],
    bearing: [i16; 2],
    format: SlotFormat,
    pixels: Vec<u8>,
}

impl Raster {
    /// `w` × `h` texels of random coverage, every fourth one empty.
    fn random(rng: &mut Rng, w: u16, h: u16, bearing: [i16; 2]) -> Self {
        let coverage = (0..usize::from(w) * usize::from(h))
            .map(|_| match rng.below(4) {
                0 => 0,
                1 => 255,
                _ => rng.below(256) as u8,
            })
            .collect();
        Self {
            size: [w, h],
            bearing,
            format: SlotFormat::Coverage,
            pixels: coverage,
        }
    }

    /// `w` × `h` texels of `value`.
    fn solid(w: u16, h: u16, bearing: [i16; 2], value: u8) -> Self {
        Self {
            size: [w, h],
            bearing,
            format: SlotFormat::Coverage,
            pixels: vec![value; usize::from(w) * usize::from(h)],
        }
    }

    /// `w` × `h` RGBA texels of random colour (straight alpha,
    /// sRGB-encoded), every fourth one clear (its colour bytes left: a
    /// clear texel draws nothing whatever they are).
    fn random_rgba(rng: &mut Rng, w: u16, h: u16, bearing: [i16; 2]) -> Self {
        let pixels = (0..usize::from(w) * usize::from(h))
            .flat_map(|_| {
                let alpha = match rng.below(4) {
                    0 => 0,
                    1 => 255,
                    _ => rng.below(256) as u8,
                };
                let mut channel = || rng.below(256) as u8;
                [channel(), channel(), channel(), alpha]
            })
            .collect();
        Self {
            size: [w, h],
            bearing,
            format: SlotFormat::Rgba8,
            pixels,
        }
    }

    /// `w` × `h` RGBA texels of `texel` (straight alpha, sRGB-encoded).
    fn rgba(w: u16, h: u16, bearing: [i16; 2], texel: [u8; 4]) -> Self {
        Self {
            size: [w, h],
            bearing,
            format: SlotFormat::Rgba8,
            pixels: texel.repeat(usize::from(w) * usize::from(h)),
        }
    }

    fn raster(&self) -> GlyphRaster<'_> {
        GlyphRaster {
            size: self.size,
            bearing: self.bearing,
            format: self.format,
            pixels: &self.pixels,
        }
    }
}

/// A scene of glyph runs (one segment each, painter's order by position),
/// its rasters, which slot shows which, its rows and its palette.
struct GlyphScene {
    width: u32,
    height: u32,
    scale: f32,
    tag: u32,
    rows: Vec<RowLocal>,
    palette: Vec<PaletteEntry>,
    rasters: Vec<Raster>,
    /// Slot index `i` shows raster `slots[i].1` at generation `slots[i].0`.
    slots: Vec<(u8, usize)>,
    /// Each segment: a run of glyphs, or of quads.
    segments: Vec<Run>,
    /// The class each glyph run is pushed with: `kui_records::Run::SLIM`
    /// (the plain glyph pipeline, text's), or 0 (the colour pipeline).
    glyph_flags: u8,
    /// Segments from this index on go in the overlay band
    /// ([`Layer::Overlay`]), drawn after the composite: last, as the
    /// oracle draws them. `usize::MAX`: none.
    overlay_from: usize,
}

#[derive(Clone)]
enum Run {
    Glyphs(Vec<GlyphRec>),
    /// Glyphs pushed without `kui_records::Run::SLIM` whatever the
    /// scene's [`GlyphScene::glyph_flags`]: a run with a colour glyph.
    Colour(Vec<GlyphRec>),
    Quads(Vec<QuadRec>),
}

fn palette() -> Vec<PaletteEntry> {
    [
        Color::rgb(0, 0, 0),
        Color::rgb(240, 240, 250),
        Color::rgba(30, 140, 230, 220),
        Color::rgba(250, 190, 20, 160),
    ]
    .map(PaletteEntry::from_color)
    .to_vec()
}

fn header(index: usize) -> SegmentHeader {
    SegmentHeader {
        id: SegmentId::new(index as u32, 0).expect("small index"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: index as u64,
        clip_group: 0,
    }
}

fn row(index: u32) -> RowIndex {
    RowIndex::new(index).expect("small index")
}

impl GlyphScene {
    fn new(width: u32, height: u32, scale: f32, root: RowLocal) -> Self {
        Self {
            width,
            height,
            scale,
            tag: tag(),
            rows: vec![root],
            palette: palette(),
            rasters: Vec::new(),
            slots: Vec::new(),
            segments: Vec::new(),
            glyph_flags: kui_records::Run::SLIM,
            overlay_from: usize::MAX,
        }
    }

    /// Add `raster`, shown by a new slot at `generation`: the slot.
    fn add(&mut self, raster: Raster, generation: u8) -> SlotRef {
        self.rasters.push(raster);
        self.slots.push((generation, self.rasters.len() - 1));
        SlotRef::new(self.slots.len() as u32 - 1, generation).expect("small index")
    }

    fn key(&self, raster: usize) -> GlyphKeyBits {
        key(self.tag, raster as u32)
    }

    /// Put every raster in `shared`'s heap.
    fn fill(&self, shared: &DeviceShared) {
        for (n, raster) in self.rasters.iter().enumerate() {
            shared
                .fill_glyph(self.key(n), &raster.raster())
                .expect("the heap has room");
        }
    }

    /// A run's local bounds as kui-records asks paint for them: the union
    /// of each glyph's raster box at the scale, placed at its origin.
    fn bounds(&self, glyphs: &[GlyphRec]) -> [f32; 4] {
        let mut bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for glyph in glyphs {
            let index = glyph.slot.index() as usize;
            let Some(&(_, raster)) = self.slots.get(index) else {
                continue;
            };
            let raster = &self.rasters[raster];
            let [bx, by] = raster.bearing.map(f32::from);
            let [w, h] = raster.size.map(f32::from);
            let s = self.scale;
            bounds[0] = bounds[0].min(glyph.origin[0] + bx / s);
            bounds[1] = bounds[1].min(glyph.origin[1] + by / s);
            bounds[2] = bounds[2].max(glyph.origin[0] + (bx + w) / s);
            bounds[3] = bounds[3].max(glyph.origin[1] + (by + h) / s);
        }
        if bounds[0] > bounds[2] {
            return [0.0; 4];
        }
        bounds
    }

    fn write_segment(&self, delta: &mut FrameDelta, index: usize) {
        let mut header = header(index);
        if index >= self.overlay_from {
            header.layer = Layer::Overlay;
        }
        let mut segment = delta.begin_segment(header);
        match &self.segments[index] {
            Run::Glyphs(glyphs) => {
                segment
                    .push_with_bounds_flagged(glyphs, self.bounds(glyphs), 1.0, self.glyph_flags)
                    .expect("one row");
            }
            Run::Colour(glyphs) => {
                segment
                    .push_with_bounds_flagged(glyphs, self.bounds(glyphs), 1.0, 0)
                    .expect("one row");
            }
            Run::Quads(quads) => segment.push(quads),
        }
        segment.finish();
    }

    fn assign(&self, delta: &mut FrameDelta) {
        for (index, &(generation, raster)) in self.slots.iter().enumerate() {
            if generation == 0 {
                continue;
            }
            let slot = SlotRef::new(index as u32, generation).expect("small index");
            delta
                .assign_slot(slot, self.key(raster))
                .expect("a glyph slot");
        }
    }

    /// A FULL delta of everything, the slots assigned.
    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for index in 0..self.segments.len() {
            self.write_segment(&mut delta, index);
        }
        for (index, row) in self.rows.iter().enumerate() {
            delta.write_row(PropId::new(index as u32, 0).expect("small"), *row);
        }
        delta.write_palette(0, &self.palette).expect("fits");
        self.assign(&mut delta);
        delta
    }

    fn config(&self) -> WindowConfig {
        WindowConfig {
            scale: self.scale,
            ..common::small_config()
        }
    }

    /// The oracle's frame, its rows resolved by [`common::resolve_rows`].
    fn oracle(&self) -> kui_oracle::OracleFrame {
        let rows = common::resolve_rows(&self.rows);
        let slots: Vec<GlyphSlot<'_>> = self
            .slots
            .iter()
            .map(|&(generation, raster)| {
                let raster = &self.rasters[raster];
                GlyphSlot {
                    generation,
                    size: raster.size,
                    bearing: raster.bearing,
                    format: raster.format,
                    pixels: &raster.pixels,
                }
            })
            .collect();
        let items: Vec<Item> = self
            .segments
            .iter()
            .flat_map(|run| match run {
                Run::Glyphs(glyphs) | Run::Colour(glyphs) => {
                    glyphs.iter().map(|&g| Item::Glyph(g)).collect::<Vec<_>>()
                }
                Run::Quads(quads) => quads.iter().map(|&q| Item::Quad(q)).collect(),
            })
            .collect();
        let dashes = DashEntry::default_table();
        kui_oracle::render_with_glyphs(
            &Scene {
                width: self.width,
                height: self.height,
                clear: [0.0; 4],
                palette: &self.palette,
                rows: &rows,
                dashes: &dashes,
            },
            &Glyphs {
                scale: self.scale,
                slots: &slots,
            },
            &items,
        )
    }

    /// The scene drawn whole by a new window on `shared`.
    fn render_on(&self, shared: &Arc<DeviceShared>) -> image::RgbaImage {
        self.draw_on(shared, |_| {}).0
    }

    /// [`Self::render_on`], the window set up by `setup` first, with the
    /// frame's report.
    fn draw_on(
        &self,
        shared: &Arc<DeviceShared>,
        setup: impl FnOnce(&mut WindowRenderer),
    ) -> (image::RgbaImage, FrameReport) {
        self.fill(shared);
        let mut window = WindowRenderer::new(shared, self.config());
        setup(&mut window);
        let target = RetainedTarget::new(shared, self.width, self.height);
        window.apply(&self.full());
        let report = window.render_full(&target);
        let image = if self.overlay_from < self.segments.len() {
            assert!(window.has_band(), "the overlay band holds its segments");
            common::read_composited(shared, &mut window, &target)
        } else {
            read_image(shared, &target)
        };
        (image, report)
    }

    /// Every `every`th raster from the first made RGBA of random colour
    /// (its size and bearing kept), and every glyph run pushed without
    /// `kui_records::Run::SLIM`: the colour pipeline draws them all.
    fn colourize(&mut self, seed: u64, every: usize) {
        let mut rng = Rng(seed);
        for raster in self.rasters.iter_mut().step_by(every) {
            let [w, h] = raster.size;
            *raster = Raster::random_rgba(&mut rng, w, h, raster.bearing);
        }
        self.glyph_flags = 0;
    }

    /// The renderer's frame against the oracle's.
    fn compare(&self, name: &str, tolerance: OracleTolerance) -> kui_oracle::OracleReport {
        let oracle = self.oracle();
        assert!(
            oracle.image().pixels().any(|p| p.0[3] > 0),
            "{name}: the oracle's frame is blank"
        );
        let report = oracle.compare(&self.render_on(&common::shared()), tolerance);
        println!("{name}: {report}");
        report
    }
}

/// A scene of `count` glyphs of random rasters at random origins (some
/// fractional and snapped), half from the palette and half literal, on
/// rows 0 (the root) and 1 (half opacity).
fn scattered(seed: u64, scale: f32, root: RowLocal, count: usize) -> GlyphScene {
    let mut rng = Rng(seed);
    let mut scene = GlyphScene::new(160, 120, scale, root);
    let mut faded = root;
    faded.opacity = 0.5;
    scene.rows.push(faded);
    let mut runs: [Vec<GlyphRec>; 2] = [Vec::new(), Vec::new()];
    for k in 0..count {
        let w = 3 + rng.below(12) as u16;
        let h = 4 + rng.below(14) as u16;
        let bearing = [rng.below(5) as i16 - 2, -(h as i16) + rng.below(4) as i16];
        let slot = scene.add(
            Raster::random(&mut rng, w, h, bearing),
            1 + rng.below(250) as u8,
        );
        let (width, height) = (
            scene.width as f32 / scale - 16.0,
            scene.height as f32 / scale - 16.0,
        );
        let origin = [
            8.0 + rng.unit() * width,
            20.0 / scale + rng.unit() * (height - 12.0 / scale),
        ];
        let paint = if k % 2 == 0 {
            Paint::slot(1 + rng.below(3) as u16)
        } else {
            Paint::Literal(Color::rgba(
                rng.below(256) as u8,
                rng.below(256) as u8,
                rng.below(256) as u8,
                128 + rng.below(128) as u8,
            ))
        };
        let row_index = (k % 3 == 2) as u32;
        let mut glyph = GlyphRec::new(origin, slot, paint, row(row_index));
        if k % 4 != 3 {
            glyph = glyph.with_common_flags(flags::SNAP);
        }
        runs[row_index as usize].push(glyph);
    }
    for run in runs {
        // Runs of a few glyphs each: one row a run.
        for chunk in run.chunks(5) {
            scene.segments.push(Run::Glyphs(chunk.to_vec()));
        }
    }
    scene
}

#[test]
fn glyphs_match_the_oracle_at_1x_and_2x() {
    for (scale, dx, dy) in [
        (1.0, 0.0, 0.0),
        (1.0, 3.25, -1.5),
        (2.0, 0.0, 0.0),
        (2.0, 1.5, 2.75),
    ] {
        let root = common::root_row(scale, dx, dy);
        let scene = scattered(0x5eed_0001 ^ scale.to_bits() as u64, scale, root, 60);
        let report = scene.compare(&format!("{scale}x at {dx}, {dy}"), OracleTolerance::EXACT);
        assert!(report.passed, "{scale}x at {dx}, {dy}: {report}");
    }
}

#[test]
fn transformed_glyphs_match_the_oracle() {
    // A zoom past the scale and a turn: the hand filter's four taps, the
    // raster mapped through the row over the scale. Both sides filter in
    // f32 the same way, and the bytes match within the compare's rounding
    // (2026-11-23: worst 0 levels over 11,499 edge pixels).
    let cases = [
        (2.0, common::root_row(3.0, 1.0, 2.0), "a 1.5x zoom at 2x"),
        (
            1.0,
            common::turned_row(1.0, 1.0, 12.0, 30.0, -6.0),
            "a 12 degree turn",
        ),
        (
            2.0,
            common::turned_row(2.0, 2.0, -30.0, 10.0, 60.0),
            "a -30 degree turn at 2x",
        ),
        (
            1.0,
            common::quarter_turn_row(1, 1.0, 150.0, -20.0),
            "a quarter turn",
        ),
    ];
    for (scale, root, name) in cases {
        let scene = scattered(0x5eed_0002, scale, root, 30);
        let report = scene.compare(name, OracleTolerance::EXACT);
        assert!(report.passed, "{name}: {report}");
    }
    let mut counted = WindowRenderer::new(&common::shared(), WindowConfig::default());
    counted.set_count_glyphs(true);
    let scene = scattered(0x5eed_0002, 2.0, common::root_row(3.0, 0.0, 0.0), 10);
    scene.fill(&common::shared());
    counted.set_scale(2.0);
    counted.apply(&scene.full());
    assert_eq!(
        counted.counters().glyphs.transformed_runs,
        scene.segments.len() as u64,
        "every run is on the transformed path"
    );
}

#[test]
fn the_queue_route_draws_the_same_glyphs() {
    let forced = common::device(&DeviceOptions {
        upload: Some(UploadRoute::QueueWrite),
        ..DeviceOptions::default()
    });
    assert_eq!(forced.route(), UploadRoute::QueueWrite);
    for scale in [1.0, 2.0] {
        let scene = scattered(0x5eed_0003, scale, common::root_row(scale, 0.5, 0.25), 40);
        let mapped = scene.render_on(&common::shared());
        let queued = scene.render_on(&forced);
        assert!(mapped.pixels().any(|p| p.0[3] > 0), "{scale}x draws");
        assert_eq!(differing(&mapped, &queued), 0, "{scale}x");
    }
}

#[test]
fn stale_and_null_generations_draw_nothing_and_are_counted() {
    let shared = common::shared();
    let mut scene = GlyphScene::new(64, 32, 1.0, common::root_row(1.0, 0.0, 0.0));
    let slot = scene.add(Raster::solid(6, 8, [0, -8], 255), 2);
    let live = GlyphRec::new([4.0, 12.0], slot, Paint::slot(1), row(0));
    let stale = GlyphRec::new(
        [20.0, 12.0],
        SlotRef::new(0, 1).unwrap(),
        Paint::slot(1),
        row(0),
    );
    let null = GlyphRec::new(
        [36.0, 12.0],
        SlotRef::new(0, 0).unwrap(),
        Paint::slot(1),
        row(0),
    );
    // Past the glyph slots: the delta refuses to assign it, and a record
    // naming it draws nothing.
    let past = SlotRef::new(GLYPH_SLOTS, 1).unwrap();
    assert!(FrameDelta::new().assign_slot(past, scene.key(0)).is_err());
    let beyond = GlyphRec::new([52.0, 12.0], past, Paint::slot(1), row(0));
    scene
        .segments
        .push(Run::Glyphs(vec![live, stale, null, beyond]));
    scene.fill(&shared);
    let mut window = WindowRenderer::new(&shared, scene.config());
    window.set_count_glyphs(true);
    let target = RetainedTarget::new(&shared, scene.width, scene.height);
    window.apply(&scene.full());
    window.render_full(&target);
    let image = read_image(&shared, &target);
    let drawn = |x0: u32| (x0..x0 + 6).any(|x| image.get_pixel(x, 8).0[3] > 0);
    assert!(drawn(4), "the live generation draws");
    assert!(!drawn(20), "a stale generation draws nothing");
    assert!(!drawn(36), "generation 0 draws nothing");
    assert!(!drawn(52), "a slot past the table draws nothing");
    let glyphs = window.counters().glyphs;
    assert_eq!((glyphs.stale, glyphs.out_of_range), (2, 1), "{glyphs:?}");
    assert_eq!((glyphs.assigned, glyphs.resident), (1, 1));
}

#[test]
fn a_full_heap_draws_nothing_for_what_did_not_fit_and_counts_it() {
    let shared = common::device(&DeviceOptions {
        glyph_heap_bytes: 256,
        ..DeviceOptions::default()
    });
    let mut scene = GlyphScene::new(96, 32, 1.0, common::root_row(1.0, 0.0, 0.0));
    let fits = scene.add(Raster::solid(12, 12, [0, -12], 255), 1);
    let late = scene.add(Raster::solid(12, 12, [0, -12], 255), 1);
    let large = scene.add(Raster::solid(20, 20, [0, -20], 255), 1);
    scene.segments.push(Run::Glyphs(vec![
        GlyphRec::new([2.0, 20.0], fits, Paint::slot(1), row(0)),
        GlyphRec::new([30.0, 20.0], late, Paint::slot(1), row(0)),
        GlyphRec::new([60.0, 24.0], large, Paint::slot(1), row(0)),
    ]));
    let fill = |n: usize| shared.fill_glyph(scene.key(n), &scene.rasters[n].raster());
    assert_eq!(fill(0), Ok(()));
    // Pin `fits` in a window's slot table so CLOCK eviction cannot evict it:
    // a full heap of pinned glyphs refuses what does not fit with `AtlasFull`.
    let mut holder = WindowRenderer::new(&shared, scene.config());
    let mut pin = FrameDelta::new();
    pin.flags.insert(DeltaFlags::FULL);
    pin.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    pin.assign_slot(fits, scene.key(0)).expect("slot 0");
    holder.apply(&pin);
    assert_eq!(fill(1), Err(GlyphUnplaced::AtlasFull));
    assert_eq!(fill(2), Err(GlyphUnplaced::TooLarge));
    assert_eq!(
        fill(1),
        Err(GlyphUnplaced::AtlasFull),
        "asked again: no retry"
    );
    assert_eq!(
        fill(2),
        Err(GlyphUnplaced::TooLarge),
        "asked again: its own reason"
    );
    let stats = shared.glyph_atlas_stats();
    assert_eq!((stats.atlas_full, stats.too_large), (1, 1), "{stats:?}");
    assert_eq!((stats.heap_bytes, stats.heap_used), (256, 144));
    let mut window = WindowRenderer::new(&shared, scene.config());
    let target = RetainedTarget::new(&shared, scene.width, scene.height);
    window.apply(&scene.full());
    window.render_full(&target);
    let image = read_image(&shared, &target);
    let drawn = |x0: u32| (x0..x0 + 12).any(|x| image.get_pixel(x, 14).0[3] > 0);
    assert!(drawn(2), "the glyph that fit draws");
    assert!(
        !drawn(30) && !drawn(62),
        "the two that did not draw nothing"
    );
    let glyphs = window.counters().glyphs;
    assert_eq!((glyphs.resident, glyphs.unplaced), (1, 2), "{glyphs:?}");
    // Once every window drops its pin on `fits`, CLOCK evicts it on demand
    // so a new glyph of the same size places cleanly.
    drop(holder);
    drop(window);
    assert_eq!(
        shared.fill_glyph(key(scene.tag, 98), &scene.rasters[0].raster()),
        Ok(())
    );
    assert_eq!(shared.glyph_atlas_stats().evicted, 1);
    let malformed = GlyphRaster {
        size: [4, 4],
        bearing: [0, 0],
        format: SlotFormat::Coverage,
        pixels: &[0; 15],
    };
    assert_eq!(
        shared.fill_glyph(key(scene.tag, 99), &malformed),
        Err(GlyphUnplaced::Malformed)
    );
    assert_eq!(shared.glyph_atlas_stats().malformed, 1);
}

#[test]
fn spare_slots_draw_nothing_through_the_glyph_kind() {
    // Through both glyph pipelines' `vs_ordered` entry points.
    for flags in [kui_records::Run::SLIM, 0] {
        spare_slots_draw_nothing(flags);
    }
}

/// [`spare_slots_draw_nothing_through_the_glyph_kind`], every glyph run
/// pushed with `flags`.
fn spare_slots_draw_nothing(flags: u8) {
    // The glyph slab is full, one translucent glyph a grid cell, so its
    // last slot holds a live record: a spare slot read as a record (an
    // index past the slab reads the last) draws it again and changes
    // pixels. Each cell's quads change counts, so the lists are built with
    // spans and patched, the glyphs' list holding spare slots too.
    const COLUMNS: usize = 16;
    const ROWS: usize = 12;
    const CELLS: usize = COLUMNS * ROWS;
    const FRAMES: u32 = 40;
    let shared = common::shared();
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut scene = GlyphScene::new(256, 192, 1.0, common::root_row(1.0, 0.0, 0.0));
    let slot = scene.add(Raster::solid(8, 9, [0, -9], 200), 3);
    scene.fill(&shared);
    let glyph = |cell: usize| {
        let (x, y) = (
            (cell % COLUMNS) as f32 * 16.0,
            (cell / COLUMNS) as f32 * 16.0,
        );
        let paint = Paint::Literal(Color::rgba(250, 200, 10, 150));
        GlyphRec::new([x + 4.0, y + 12.0], slot, paint, row(0))
    };
    let quads = |rng: &mut Rng, cell: usize| {
        let (x, y) = (
            (cell % COLUMNS) as f32 * 16.0,
            (cell / COLUMNS) as f32 * 16.0,
        );
        (0..=rng.below(4))
            .map(|k| {
                let inset = 1.0 + k as f32;
                let paint = Paint::Literal(Color::rgba(40 * k as u8, 120, 90, 120));
                QuadRec::new(
                    [x + inset, y + inset, x + 15.0 - inset, y + 15.0 - inset],
                    paint,
                    row(0),
                )
            })
            .collect::<Vec<_>>()
    };
    let write = |delta: &mut FrameDelta, cell: usize, quads: &[QuadRec]| {
        let glyphs = [glyph(cell)];
        let mut segment = delta.begin_segment(header(cell));
        segment.push(quads);
        segment
            .push_with_bounds_flagged(&glyphs, scene.bounds(&glyphs), 1.0, flags)
            .expect("one row");
        segment.finish();
    };
    let mut cells: Vec<Vec<QuadRec>> = (0..CELLS).map(|cell| quads(&mut rng, cell)).collect();
    let mut first = FrameDelta::new();
    first.flags.insert(DeltaFlags::FULL);
    for (cell, quads) in cells.iter().enumerate() {
        write(&mut first, cell, quads);
    }
    first.write_row(common::root_prop(), scene.rows[0]);
    first.write_palette(0, &scene.palette).expect("fits");
    scene.assign(&mut first);
    let config = WindowConfig {
        transient_records: 0,
        max_rows: 1,
        max_glyphs: CELLS as u32,
        ..scene.config()
    };
    let mut layered = WindowRenderer::new(&shared, config);
    let mut reference = WindowRenderer::new(&shared, config);
    reference.set_encode_mode(EncodeMode::PerRun);
    let targets = [0, 1].map(|_| RetainedTarget::new(&shared, scene.width, scene.height));
    let (mut delta, mut spare) = (FrameDelta::new(), 0);
    for frame in 0..=FRAMES {
        let applied = if frame == 0 { &first } else { &delta };
        layered.apply(applied);
        reference.apply(applied);
        let report = layered.render_full(&targets[0]);
        reference.render_full(&targets[1]);
        let [pixels, expected] = [0, 1].map(|at| targets[at].read_pixels(&shared));
        assert!(pixels.chunks(4).any(|p| p != [0; 4]), "frame {frame} draws");
        assert_eq!(
            differing(&pixels, &expected),
            0,
            "frame {frame}: the lists and the reference differ; {report:?}"
        );
        spare += u32::from(frame > 0 && report.spare_slots > 0);
        delta.reset();
        for _ in 0..=rng.below(4) {
            let cell = rng.below(CELLS as u64) as usize;
            cells[cell] = quads(&mut rng, cell);
            write(&mut delta, cell, &cells[cell]);
        }
    }
    let counters = layered.counters();
    assert!(
        spare > FRAMES / 2 && counters.encode.order_patches > 0,
        "class {flags}: {spare} frames with spare slots; {:?}",
        counters.encode
    );
    let store = counters.store;
    assert_eq!(
        (store.slab_grows, store.over_budget, store.not_drawn),
        (0, 0, 0),
        "the glyph slab stays full; {store:?}"
    );
}

#[test]
fn two_windows_draw_one_atlas_entry() {
    let shared = common::device(&DeviceOptions::default());
    let mut scene = GlyphScene::new(48, 32, 1.0, common::root_row(1.0, 0.0, 0.0));
    let mut rng = Rng(0x7);
    let slot = scene.add(Raster::random(&mut rng, 14, 11, [1, -11]), 9);
    scene.segments.push(Run::Glyphs(vec![GlyphRec::new(
        [10.0, 20.0],
        slot,
        Paint::slot(1),
        row(0),
    )]));
    scene.fill(&shared);
    let stats = shared.glyph_atlas_stats();
    assert_eq!((stats.entries, stats.heap_used), (1, 160), "one block");
    let draw = |window: &mut WindowRenderer| {
        let target = RetainedTarget::new(&shared, scene.width, scene.height);
        window.apply(&scene.full());
        window.render_full(&target);
        to_rgba(target.read_pixels(&shared))
    };
    let mut first = WindowRenderer::new(&shared, scene.config());
    let mut second = WindowRenderer::new(&shared, scene.config());
    let (a, b) = (draw(&mut first), draw(&mut second));
    assert!(a.chunks(4).any(|p| p[3] > 0), "it draws");
    assert_eq!(differing(&a, &b), 0, "both windows draw the one raster");
    let stats = shared.glyph_atlas_stats();
    assert_eq!((stats.entries, stats.referenced), (1, 1), "{stats:?}");
    drop(first);
    assert_eq!(
        shared.glyph_atlas_stats().referenced,
        1,
        "the second still shows it"
    );
    drop(second);
    assert_eq!(
        shared.glyph_atlas_stats().referenced,
        0,
        "no window shows it"
    );
}

#[test]
fn an_rgba_slot_draws_on_the_colour_pipeline_and_nothing_on_the_plain_one() {
    // The plain pipeline refuses an RGBA entry: a run flagged slim that
    // shows one anyway (a wrong class) draws a blank glyph there, never its
    // bytes read as coverage (none zero: they would light every pixel of
    // its box). Unflagged, the colour pipeline draws it as the oracle does,
    // in two windows from one atlas entry. Both slots show their rasters
    // either way, so the RGBA format reached each slot table.
    for scale in [1.0, 2.0] {
        for flags in [kui_records::Run::SLIM, 0] {
            let what = if flags == 0 { "colour" } else { "plain" };
            let shared = common::device(&DeviceOptions::default());
            let mut scene = GlyphScene::new(64, 48, scale, common::root_row(scale, 0.0, 0.0));
            scene.glyph_flags = flags;
            let plain = scene.add(Raster::solid(6, 6, [0, -6], 255), 1);
            let color = scene.add(Raster::rgba(6, 6, [0, -6], [230, 40, 20, 255]), 1);
            let coverage = GlyphRec::new([4.0, 20.0], plain, Paint::slot(1), row(0));
            scene.segments.push(Run::Glyphs(vec![
                coverage,
                GlyphRec::new([20.0, 20.0], color, Paint::slot(1), row(0)),
            ]));
            scene.fill(&shared);
            let stats = shared.glyph_atlas_stats();
            assert_eq!(
                (
                    stats.resident,
                    stats.color_resident,
                    stats.color_bytes,
                    stats.heap_used
                ),
                (2, 1, 144, 192),
                "6 × 6 texels: 36 coverage bytes (a 48-byte block) and 144 RGBA bytes"
            );
            assert_eq!(
                (stats.heap_bytes, stats.rgba_budget),
                (4 << 20, 1 << 20),
                "the default budget: a quarter of the heap"
            );
            let draw = |window: &mut WindowRenderer| {
                let target = RetainedTarget::new(&shared, scene.width, scene.height);
                window.apply(&scene.full());
                let report = window.render_full(&target);
                (read_image(&shared, &target), report)
            };
            let mut first = WindowRenderer::new(&shared, scene.config());
            let mut second = WindowRenderer::new(&shared, scene.config());
            let ((image, report), (again, _)) = (draw(&mut first), draw(&mut second));
            for window in [&first, &second] {
                let glyphs = window.counters().glyphs;
                assert_eq!(
                    (glyphs.resident, glyphs.pending, glyphs.unplaced),
                    (2, 0, 0),
                    "{scale}x, {what}: both slots show their rasters: {glyphs:?}"
                );
            }
            assert_eq!(differing(image.as_raw(), again.as_raw()), 0);
            let lit = |x: f32| {
                let [left, bottom] = [x * scale, 20.0 * scale].map(|v| v as u32);
                (left..left + 6)
                    .flat_map(|x| (bottom - 6..bottom).map(move |y| (x, y)))
                    .filter(|&(x, y)| image.get_pixel(x, y).0[3] > 0)
                    .count()
            };
            assert_eq!(
                lit(4.0),
                36,
                "{scale}x, {what}: the coverage glyph fills its box"
            );
            assert_eq!(
                report.color_draws,
                u32::from(flags == 0),
                "{scale}x, {what}: {report:?}"
            );
            if flags == 0 {
                assert_eq!(lit(20.0), 36, "{scale}x: the RGBA glyph fills its box");
            } else {
                assert_eq!(lit(20.0), 0, "{scale}x: the RGBA glyph draws nothing");
                // Everything else as the oracle draws it without that glyph.
                scene.segments = vec![Run::Glyphs(vec![coverage])];
            }
            let report = scene.oracle().compare(&image, OracleTolerance::EXACT);
            assert!(report.passed, "{scale}x, {what}: {report}");
            let stats = shared.glyph_atlas_stats();
            assert_eq!((stats.entries, stats.referenced), (2, 2), "one entry each");
        }
    }
}

/// The 1.5x zoom's RGBA case against the oracle: [`OracleTolerance::EXACT`]
/// but for an edge pixel one linear level off. One edge pixel of 4,308
/// read that (2026-12-08: a stored byte 2 off in a dark channel, where the
/// sRGB encode is steepest). The oracle decoding with the shader's own
/// `pow` formula read the same, so it is not the sRGB decode; a pixel
/// centre on a texel edge at that zoom, or overlapping translucent blends
/// each rounded to the target's bytes, are the likely causes. The other
/// seven cases are held to `EXACT`.
const ZOOM_RGBA: OracleTolerance = OracleTolerance {
    edge: 1,
    ..OracleTolerance::EXACT
};

#[test]
fn a_label_that_gains_and_loses_a_colour_glyph_draws_as_a_fresh_window() {
    // One label of six turns its run's class on frames that change nothing
    // else (an emoji typed into it, deleted, typed again), each drawn with
    // `render` in its damaged rects: the store moves its entry between the
    // plain and the colour pipeline in place, and each frame is a fresh
    // window's, and the oracle's.
    let shared = common::shared();
    let mut rng = Rng(0xf11b);
    let mut scene = GlyphScene::new(128, 64, 1.0, common::root_row(1.0, 0.0, 0.0));
    let label = |scene: &mut GlyphScene, rng: &mut Rng, k: usize, emoji: bool| {
        let (x, y) = (4.0 + 40.0 * (k % 3) as f32, 24.0 + 30.0 * (k / 3) as f32);
        (0..3)
            .map(|n| {
                let raster = if emoji && n == 1 {
                    Raster::random_rgba(rng, 8, 10, [0, -10])
                } else {
                    Raster::random(rng, 8, 10, [0, -10])
                };
                let slot = scene.add(raster, 1);
                GlyphRec::new([x + 10.0 * n as f32, y], slot, Paint::slot(2), row(0))
            })
            .collect::<Vec<_>>()
    };
    for k in 0..6 {
        let glyphs = label(&mut scene, &mut rng, k, false);
        scene.segments.push(Run::Glyphs(glyphs));
    }
    let plain = label(&mut scene, &mut rng, 4, false);
    let colour = label(&mut scene, &mut rng, 4, true);
    scene.fill(&shared);
    let mut window = WindowRenderer::new(&shared, scene.config());
    let target = RetainedTarget::new(&shared, scene.width, scene.height);
    window.apply(&scene.full());
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    for (frame, emoji) in [true, false, true].into_iter().enumerate() {
        scene.segments[4] = if emoji {
            Run::Colour(colour.clone())
        } else {
            Run::Glyphs(plain.clone())
        };
        let mut delta = FrameDelta::new();
        scene.write_segment(&mut delta, 4);
        window.apply(&delta);
        let report = window.render(&target);
        assert!(
            matches!(report.outcome, Outcome::Damaged(_)),
            "frame {frame}: {report:?}"
        );
        assert_eq!(
            report.color_draws > 0,
            emoji,
            "frame {frame}: the label's draw: {report:?}"
        );
        let image = read_image(&shared, &target);
        let fresh = scene.render_on(&shared);
        assert_eq!(
            differing(image.as_raw(), fresh.as_raw()),
            0,
            "frame {frame}: a fresh window's"
        );
        let oracle = scene.oracle().compare(&image, OracleTolerance::EXACT);
        assert!(oracle.passed, "frame {frame}: {oracle}");
    }
}

#[test]
fn a_full_heap_of_rgba_rasters_draws_what_fit_in_its_own_colour() {
    // A 256-byte heap: two 8 × 4 RGBA rasters (128 bytes each) a window
    // shows fill it, so a third is refused as `AtlasFull` and draws
    // nothing; the two draw in their own colours.
    let shared = common::device(&DeviceOptions {
        glyph_heap_bytes: 256,
        ..DeviceOptions::default()
    });
    let mut scene = GlyphScene::new(64, 16, 1.0, common::root_row(1.0, 0.0, 0.0));
    let colours = [[230, 40, 20, 255], [20, 160, 60, 255], [40, 60, 230, 255]];
    let slots = colours.map(|texel| scene.add(Raster::rgba(8, 4, [0, -4], texel), 1));
    let at = |k: usize| [4.0 + 20.0 * k as f32, 10.0];
    let glyphs = (0..3)
        .map(|k| GlyphRec::new(at(k), slots[k], Paint::slot(1), row(0)))
        .collect();
    scene.segments.push(Run::Colour(glyphs));
    let fill = |n: usize| shared.fill_glyph(scene.key(n), &scene.rasters[n].raster());
    assert_eq!((fill(0), fill(1)), (Ok(()), Ok(())));
    // A window pins the two, so CLOCK cannot evict them for the third.
    let mut holder = WindowRenderer::new(&shared, scene.config());
    let mut pin = FrameDelta::new();
    pin.flags.insert(DeltaFlags::FULL);
    pin.write_row(common::root_prop(), scene.rows[0]);
    for (n, &slot) in slots.iter().enumerate().take(2) {
        pin.assign_slot(slot, scene.key(n)).expect("a slot");
    }
    holder.apply(&pin);
    assert_eq!(fill(2), Err(GlyphUnplaced::AtlasFull));
    let mut window = WindowRenderer::new(&shared, scene.config());
    window.apply(&scene.full());
    let target = RetainedTarget::new(&shared, scene.width, scene.height);
    let report = window.render_full(&target);
    assert_eq!(report.color_draws, 1, "{report:?}");
    let image = read_image(&shared, &target);
    let pixel = |k: usize| image.get_pixel(8 + 20 * k as u32, 8).0;
    assert_eq!([pixel(0), pixel(1)], [colours[0], colours[1]]);
    assert_eq!(pixel(2), [0; 4], "the refused raster draws nothing");
    let glyphs = window.counters().glyphs;
    assert_eq!((glyphs.resident, glyphs.unplaced), (2, 1), "{glyphs:?}");
    let stats = shared.glyph_atlas_stats();
    assert_eq!(
        (stats.color_resident, stats.heap_used, stats.atlas_full),
        (2, 256, 1),
        "{stats:?}"
    );
}

#[test]
fn more_shown_rgba_rasters_than_the_budget_all_draw() {
    // A 64-byte RGBA budget and the default heap: twelve 6 × 6 RGBA rasters
    // (144 bytes each, 1,728 in all) a window shows are all placed and all
    // draw. The budget orders evictions and never refuses: one more past
    // it, with free heap, is placed too.
    let shared = common::device(&DeviceOptions {
        rgba_budget_bytes: Some(64),
        ..DeviceOptions::default()
    });
    let mut scene = GlyphScene::new(200, 16, 1.0, common::root_row(1.0, 0.0, 0.0));
    let glyphs = (0..12u8)
        .map(|n| {
            let texel = [20 + 18 * n, 200 - 12 * n, 90, 255];
            let slot = scene.add(Raster::rgba(6, 6, [0, -6], texel), 1);
            GlyphRec::new(
                [4.0 + 16.0 * f32::from(n), 12.0],
                slot,
                Paint::slot(1),
                row(0),
            )
        })
        .collect();
    scene.segments.push(Run::Colour(glyphs));
    let (image, report) = scene.draw_on(&shared, |_| {});
    assert_eq!(report.color_draws, 1, "{report:?}");
    let stats = shared.glyph_atlas_stats();
    assert_eq!(
        (
            stats.color_resident,
            stats.color_bytes,
            stats.evicted,
            stats.atlas_full
        ),
        (12, 1_728, 0, 0),
        "{stats:?}"
    );
    for n in 0..12u32 {
        let lit = (4 + 16 * n..10 + 16 * n)
            .flat_map(|x| (6..12).map(move |y| (x, y)))
            .filter(|&(x, y)| image.get_pixel(x, y).0[3] == 255)
            .count();
        assert_eq!(lit, 36, "raster {n} draws its box");
    }
    let report = scene.oracle().compare(&image, OracleTolerance::EXACT);
    assert!(report.passed, "{report}");
    let extra = Raster::rgba(6, 6, [0, -6], [10, 10, 10, 255]);
    assert_eq!(
        shared.fill_glyph(key(scene.tag, 999), &extra.raster()),
        Ok(())
    );
    let stats = shared.glyph_atlas_stats();
    assert_eq!((stats.color_resident, stats.evicted), (13, 0), "{stats:?}");
}

#[test]
fn rgba_glyphs_match_the_oracle_at_1x_2x_and_transformed() {
    // Every other raster RGBA of random colour (straight alpha, some clear,
    // some opaque), every run on the colour pipeline: coverage and RGBA
    // glyphs side by side, from the palette and from literal paints of
    // alpha 128 and up, on the root row and on one of opacity 0.5. The
    // transformed rows take the four-tap filter, each tap decoded first.
    let cases = [
        (1.0, common::root_row(1.0, 0.0, 0.0), "1x"),
        (1.0, common::root_row(1.0, 3.25, -1.5), "1x at 3.25, -1.5"),
        (2.0, common::root_row(2.0, 0.0, 0.0), "2x"),
        (2.0, common::root_row(2.0, 1.5, 2.75), "2x at 1.5, 2.75"),
        (2.0, common::root_row(3.0, 1.0, 2.0), "a 1.5x zoom at 2x"),
        (
            1.0,
            common::turned_row(1.0, 1.0, 12.0, 30.0, -6.0),
            "a 12 degree turn",
        ),
        (
            2.0,
            common::turned_row(2.0, 2.0, -30.0, 10.0, 60.0),
            "a -30 degree turn at 2x",
        ),
        (
            1.0,
            common::quarter_turn_row(1, 1.0, 150.0, -20.0),
            "a quarter turn",
        ),
    ];
    //
    // One more RGBA glyph sits in the overlay band, drawn after the
    // composite through the colour pipeline's direct entry; and the frame
    // drawn per run, and with every run direct, is the layered frame pixel
    // for pixel (an emoji in a long segment or the overlay band draws
    // through that entry).
    let shared = common::shared();
    let mut failed = Vec::new();
    for (scale, root, name) in cases {
        let mut scene = scattered(0x5eed_00c0, scale, root, 40);
        scene.colourize(0xc0_1005, 2);
        let mut rng = Rng(0x000e_71a7);
        let slot = scene.add(Raster::random_rgba(&mut rng, 11, 9, [-5, -8]), 7);
        let centre = [
            scene.width as f32 / scale / 2.0,
            scene.height as f32 / scale / 2.0,
        ];
        scene.overlay_from = scene.segments.len();
        scene.segments.push(Run::Colour(vec![GlyphRec::new(
            centre,
            slot,
            Paint::slot(1),
            row(0),
        )]));
        let name = format!("RGBA, {name}");
        let (image, report) = scene.draw_on(&shared, |_| {});
        assert!(report.color_draws > 0, "{name}: {report:?}");
        let tolerance = if name.ends_with("zoom at 2x") {
            ZOOM_RGBA
        } else {
            OracleTolerance::EXACT
        };
        let oracle = scene.oracle().compare(&image, tolerance);
        println!("{name}: {oracle}");
        if !oracle.passed {
            failed.push(format!("{name}: {oracle}"));
        }
        let per_run = scene
            .draw_on(&shared, |window| window.set_encode_mode(EncodeMode::PerRun))
            .0;
        let (direct, direct_report) = scene.draw_on(&shared, |window| window.set_direct_min(1));
        // The redraw took the direct entry: its frame orders nothing, where
        // the layered frame orders its runs.
        if report.ordered_instances == 0 || direct_report.ordered_instances != 0 {
            failed.push(format!(
                "{name}: ordered {} layered, {} with every run direct",
                report.ordered_instances, direct_report.ordered_instances
            ));
        }
        for (how, other) in [("per run", per_run), ("every run direct", direct)] {
            let differ = differing(image.as_raw(), other.as_raw());
            if differ != 0 {
                failed.push(format!("{name}, {how}: {differ} pixels differ"));
            }
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

#[test]
fn rgba_glyphs_are_cut_to_their_rows_clip_as_the_oracle_cuts_them() {
    // [`clip_matrix`]'s cases with every other raster RGBA (the slivers'
    // one raster among them): each texel is the open frame's times the
    // pixel's share of the box, and the frame is the oracle's.
    let shared = common::shared();
    let mut all = kui_oracle::OracleReport {
        passed: true,
        ..kui_oracle::OracleReport::default()
    };
    for scale in [1.0f32, 2.0] {
        for clip in CLIPS {
            for slivers in [false, true] {
                if slivers && (!clip.draws() || clip == Clip::Turned) {
                    continue;
                }
                let set = if slivers { "slivers" } else { "spread" };
                let name = format!("clipped RGBA glyphs ({set}), {clip:?} at {scale}x");
                let mut scene = clip_matrix(scale, clip, slivers);
                scene.colourize(0xc11d_c010, 2);
                let open = scene.render_on(&shared);
                scene.rows.splice(1..4, clip_rows(clip, true));
                let cut = scene.render_on(&shared);
                let oracle = scene.oracle();
                let report = oracle.compare(&cut, OracleTolerance::EXACT);
                println!("{name}: {report}");
                all.merge(&report);
                let clip_box = common::resolve_rows(&scene.rows)[4].clip_box;
                assert_cut(&name, &open, &cut, clip_box, clip.draws());
            }
        }
    }
    println!("clipped RGBA glyphs, every case: {all}");
    assert!(all.passed, "clipped RGBA glyphs: {all}");
}

#[test]
fn a_colour_glyph_takes_its_paints_alpha_and_never_its_rgb() {
    // One opaque RGBA raster under four paints and a faded row. Its colour
    // shows under any paint's RGB (a selection's white text, a blue link),
    // its paint's alpha and its row's opacity fade it, and its texels are
    // decoded from sRGB before they blend: an opaque one lands as stored.
    const RED: [u8; 4] = [230, 40, 20, 255];
    let mut scene = GlyphScene::new(96, 24, 1.0, common::root_row(1.0, 0.0, 0.0));
    let mut faded = scene.rows[0];
    faded.opacity = 0.5;
    scene.rows.push(faded);
    let slot = scene.add(Raster::rgba(8, 8, [0, -8], RED), 1);
    let white = Paint::Literal(Color::rgb(255, 255, 255));
    let paints = [
        white,
        Paint::Literal(Color::rgb(20, 60, 250)),
        Paint::Literal(Color::rgba(20, 60, 250, 128)),
        // The palette's (250, 190, 20, 160).
        Paint::slot(3),
    ];
    let at = |k: usize| [4.0 + 16.0 * k as f32, 12.0];
    let glyphs = (0..paints.len())
        .map(|k| GlyphRec::new(at(k), slot, paints[k], row(0)))
        .collect();
    scene.segments.push(Run::Colour(glyphs));
    scene
        .segments
        .push(Run::Colour(vec![GlyphRec::new(at(4), slot, white, row(1))]));
    let (image, report) = scene.draw_on(&common::shared(), |_| {});
    assert_eq!(report.color_draws, 1, "{report:?}");
    let pixel = |k: usize| image.get_pixel(8 + 16 * k as u32, 8).0;
    let near = |got: [u8; 4], want: [u8; 4]| got.iter().zip(want).all(|(&a, b)| a.abs_diff(b) <= 1);
    assert_eq!(pixel(0), RED, "white paint: the raster's own colour");
    assert_eq!(pixel(1), RED, "a blue paint: the same");
    for k in [2, 3, 4] {
        let [r, g, b, a] = pixel(k);
        let alpha = [128, 160, 128][k - 2];
        assert!(a.abs_diff(alpha) <= 1, "glyph {k}: alpha {a}, not {alpha}");
        assert!(
            r > 4 * g && g > b,
            "glyph {k}: red still, [{r}, {g}, {b}, {a}]"
        );
    }
    assert!(
        near(pixel(2), pixel(4)),
        "paint alpha 0.5 fades as opacity 0.5 does"
    );
    let report = scene.oracle().compare(&image, OracleTolerance::EXACT);
    assert!(report.passed, "{report}");
}

#[test]
fn both_glyph_pipelines_draw_coverage_glyphs_within_exact() {
    // The colour pipeline draws coverage as the plain one does (its
    // coverage path is the same code, from one module): each frame is the
    // oracle's within `EXACT`, which counts a stored byte one level off as
    // none.
    let cases = [
        (1.0, common::root_row(1.0, 3.25, -1.5), "1x"),
        (2.0, common::root_row(2.0, 1.5, 2.75), "2x"),
        (2.0, common::root_row(3.0, 1.0, 2.0), "a 1.5x zoom at 2x"),
        (
            1.0,
            common::turned_row(1.0, 1.0, 12.0, 30.0, -6.0),
            "a 12 degree turn",
        ),
    ];
    let shared = common::shared();
    for (scale, root, name) in cases {
        let mut scene = scattered(0x5eed_00c7, scale, root, 40);
        let (plain, report) = scene.draw_on(&shared, |_| {});
        assert_eq!(report.color_draws, 0, "{name}: {report:?}");
        scene.glyph_flags = 0;
        let (colour, report) = scene.draw_on(&shared, |_| {});
        assert!(report.color_draws > 0, "{name}: {report:?}");
        let oracle = scene.oracle();
        for (image, pipeline) in [(&plain, "plain"), (&colour, "colour")] {
            let report = oracle.compare(image, OracleTolerance::EXACT);
            println!("{name}, {pipeline}: {report}");
            assert!(report.passed, "{name}, {pipeline}: {report}");
        }
        let worst = plain
            .as_raw()
            .iter()
            .zip(colour.as_raw())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        println!("{name}: the pipelines' bytes differ by {worst} at most");
        assert!(worst <= 1, "{name}: {worst} levels apart");
    }
}

#[test]
fn a_long_plain_block_between_colour_runs_draws_on_the_plain_pipeline() {
    // Glyph runs split as quads' do: with the split's minimum at four
    // records, eight plain runs between two colour runs are cut out of the
    // colour draw onto the plain pipeline (three draws, two of them
    // colour); at the default minimum the bucket is one colour draw. The
    // pixels are the same, and the oracle's.
    let mut rng = Rng(0x5911);
    let mut scene = GlyphScene::new(176, 24, 1.0, common::root_row(1.0, 0.0, 0.0));
    let glyph = |scene: &mut GlyphScene, rng: &mut Rng, k: usize, color: bool| {
        let raster = if color {
            Raster::random_rgba(rng, 8, 10, [0, -10])
        } else {
            Raster::random(rng, 8, 10, [0, -10])
        };
        let slot = scene.add(raster, 1);
        GlyphRec::new([4.0 + 16.0 * k as f32, 16.0], slot, Paint::slot(2), row(0))
    };
    let first = glyph(&mut scene, &mut rng, 0, true);
    scene.segments.push(Run::Colour(vec![first]));
    for k in 1..=8 {
        let plain = glyph(&mut scene, &mut rng, k, false);
        scene.segments.push(Run::Glyphs(vec![plain]));
    }
    let last = glyph(&mut scene, &mut rng, 9, true);
    scene.segments.push(Run::Colour(vec![last]));
    let shared = common::shared();
    let (split, cut) = scene.draw_on(&shared, |window| window.set_quad_split(4, true));
    let (whole, one) = scene.draw_on(&shared, |_| {});
    assert_eq!(
        (cut.color_draws, one.color_draws, cut.draws - one.draws),
        (2, 1, 2),
        "{cut:?}\n{one:?}"
    );
    assert_eq!(differing(split.as_raw(), whole.as_raw()), 0);
    let report = scene.oracle().compare(&split, OracleTolerance::EXACT);
    assert!(report.passed, "{report}");
}

#[test]
fn a_forged_rgba_entry_past_the_heap_or_off_a_word_draws_nothing() {
    // Entries no assignment writes, forged into the slot table beside a
    // control: the opaque raster at the heap's start (rows 0-3), drawn
    // again through a forged entry of its own (rows 4-7), which shows the
    // forged entries reach the table and the raster is at the heap's start.
    // A 32,768 × 32,769 RGBA raster there (its
    // bytes, four a texel, overflow a u32 to 131,072, which would fit) and
    // an 8 × 4 one a byte past a word (read from the word before, the
    // control's texels) would light their boxes from the control's texels;
    // the colour pipeline's checks refuse both.
    use kui_records::SlotEntry;
    let shared = common::device(&DeviceOptions::default());
    let mut scene = GlyphScene::new(64, 32, 1.0, common::root_row(1.0, 0.0, 0.0));
    let red = scene.add(Raster::rgba(64, 4, [0, -4], [230, 40, 20, 255]), 1);
    scene.fill(&shared);
    let forged = |index: u32, location: u32, size: [u16; 2], origin: [f32; 2]| {
        let entry = SlotEntry::new(location, size, [0, 0], 1, SlotFormat::Rgba8);
        let slot = SlotRef::new(index, 1).expect("a slot");
        (
            index,
            entry,
            GlyphRec::new(origin, slot, Paint::slot(1), row(0)),
        )
    };
    let cases = [
        forged(5, 0, [64, 4], [0.0, 4.0]),
        forged(6, 0, [32_768, 32_769], [0.0, 8.0]),
        forged(7, 2, [8, 4], [40.0, 20.0]),
    ];
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    let mut glyphs = vec![GlyphRec::new([0.0, 4.0], red, Paint::slot(1), row(0))];
    glyphs.extend(cases.iter().map(|case| case.2));
    let mut segment = delta.begin_segment(header(0));
    segment
        .push_with_bounds_flagged(&glyphs, [0.0, 0.0, 64.0, 32.0], 1.0, 0)
        .expect("one row");
    segment.finish();
    delta.write_row(common::root_prop(), scene.rows[0]);
    delta.write_palette(0, &scene.palette).expect("fits");
    scene.assign(&mut delta);
    let mut window = WindowRenderer::new(&shared, scene.config());
    window.apply(&delta);
    for (index, entry, _) in cases {
        window.forge_slot_entry(index, entry);
    }
    window.apply(&FrameDelta::new());
    let target = RetainedTarget::new(&shared, scene.width, scene.height);
    window.render_full(&target);
    let image = read_image(&shared, &target);
    let lit = |rows: std::ops::Range<u32>| {
        rows.flat_map(|y| (0..64).map(move |x| (x, y)))
            .filter(|&(x, y)| image.get_pixel(x, y).0[3] > 0)
            .count()
    };
    assert_eq!(lit(0..4), 256, "the raster draws");
    assert_eq!(lit(4..8), 256, "the forged control draws");
    assert_eq!(
        lit(8..32),
        0,
        "the forged entries past the checks draw nothing"
    );
}

#[test]
fn the_device_s_rgba_budget_orders_evictions_and_never_refuses() {
    // A 512-byte heap: three RGBA rasters a window shows (192 bytes), then
    // five more 64-byte blocks no window shows, in this order: coverage,
    // RGBA, coverage, coverage, coverage. The heap is full; a new coverage
    // raster evicts one block.
    let plain = Raster::solid(8, 8, [0, -8], 255);
    let color = Raster::rgba(4, 4, [0, -4], [20, 200, 90, 255]);
    let run = |budget: u64| {
        let shared = common::device(&DeviceOptions {
            glyph_heap_bytes: 512,
            rgba_budget_bytes: Some(budget),
            ..DeviceOptions::default()
        });
        let mut scene = GlyphScene::new(64, 32, 1.0, common::root_row(1.0, 0.0, 0.0));
        let shown: Vec<GlyphRec> = (0..3)
            .map(|n| {
                let slot = scene.add(color.clone(), 1);
                GlyphRec::new([4.0 + 8.0 * n as f32, 20.0], slot, Paint::slot(1), row(0))
            })
            .collect();
        scene.segments.push(Run::Glyphs(shown));
        scene.fill(&shared);
        let mut window = WindowRenderer::new(&shared, scene.config());
        window.apply(&scene.full());
        for (n, raster) in [&plain, &color, &plain, &plain, &plain]
            .into_iter()
            .enumerate()
        {
            let placed = shared.fill_glyph(key(scene.tag, 100 + n as u32), &raster.raster());
            assert_eq!(placed, Ok(()), "{n}");
        }
        let stats = shared.glyph_atlas_stats();
        assert_eq!(
            (stats.heap_used, stats.color_resident, stats.rgba_budget),
            (512, 4, budget)
        );
        assert_eq!(
            shared.fill_glyph(key(scene.tag, 200), &plain.raster()),
            Ok(())
        );
        let glyphs = window.counters().glyphs;
        assert_eq!((glyphs.resident, glyphs.unplaced), (3, 0), "{glyphs:?}");
        (shared, scene.tag, window)
    };
    // Within a budget of 512 bytes, CLOCK takes the coldest block: the
    // first coverage one.
    let (shared, ..) = run(512);
    let stats = shared.glyph_atlas_stats();
    assert_eq!((stats.evicted, stats.color_resident), (1, 4), "{stats:?}");
    // Past a budget of 64 bytes, the RGBA block no window shows goes first.
    let (shared, tag, window) = run(64);
    let stats = shared.glyph_atlas_stats();
    assert_eq!(
        (stats.evicted, stats.color_resident, stats.color_bytes),
        (1, 3, 192),
        "{stats:?}"
    );
    // Every RGBA block left is shown: an RGBA raster past the budget takes
    // a coverage block's room, and nothing is refused.
    assert_eq!(shared.fill_glyph(key(tag, 201), &color.raster()), Ok(()));
    let stats = shared.glyph_atlas_stats();
    assert_eq!(
        (stats.evicted, stats.color_resident, stats.atlas_full),
        (2, 4, 0),
        "{stats:?}"
    );
    assert_eq!(window.counters().glyphs.resident, 3);
}

#[test]
fn a_clipped_glyph_draws_only_its_inside_half_with_no_texel_moved() {
    // At 1x and 2x on the normal path, and zoomed twice past a 1x window on
    // the transformed path, whose strip is clamped to the clip too; turned
    // under the clip, where the strip is not clamped (its axes are off the
    // device's) and the clip share alone cuts it.
    let shared = common::shared();
    let mut rng = Rng(0x11);
    for (scale, zoom, turn, name) in [
        (1.0, 1.0, 0.0, "1x"),
        (2.0, 1.0, 0.0, "2x"),
        (1.0, 2.0, 0.0, "a 2x zoom at 1x"),
        (1.0, 1.0, 20.0f32, "turned 20 degrees at 1x"),
    ] {
        // Root units to device pixels.
        let units = scale * zoom;
        // The glyph on a plain row under the root, then on a scroll row
        // whose viewport cuts the raster at device x = 20.
        let mut scene = GlyphScene::new(64, 48, scale, common::root_row(units, 0.0, 0.0));
        scene
            .rows
            .push(RowLocal::new(Some(row(0)), RowKind::Opacity));
        let slot = scene.add(Raster::random(&mut rng, 20, 16, [0, -16]), 5);
        let glyph = if turn == 0.0 {
            GlyphRec::new([10.0 / units, 40.0 / units], slot, Paint::slot(1), row(1))
        } else {
            // On a row under the clip's, turned about the glyph's origin.
            let (sin, cos) = turn.to_radians().sin_cos();
            scene
                .rows
                .push(RowLocal::new(Some(row(1)), RowKind::Affine).with_affine([
                    [cos, sin],
                    [-sin, cos],
                    [10.0 / units, 40.0 / units],
                ]));
            GlyphRec::new([0.0, 0.0], slot, Paint::slot(1), row(2))
        };
        scene
            .segments
            .push(Run::Glyphs(vec![glyph.with_common_flags(flags::SNAP)]));
        let open = scene.render_on(&shared);
        let mut scroll = RowLocal::new(Some(row(0)), RowKind::Scroll);
        scroll.params = [0.0, 0.0, 20.0 / units, 48.0 / units];
        scene.rows[1] = scroll;
        let cut = scene.render_on(&shared);
        let mut inside = 0;
        for y in 0..scene.height {
            for x in 0..scene.width {
                let (a, b) = (open.get_pixel(x, y).0, cut.get_pixel(x, y).0);
                if x < 20 {
                    assert_eq!(a, b, "{name}: ({x}, {y}) inside the clip moved");
                    inside += u32::from(a[3] > 0);
                } else {
                    assert_eq!(b[3], 0, "{name}: ({x}, {y}) outside the clip drew");
                }
            }
        }
        assert!(inside > 20, "{name}: the inside part draws");
        assert!(
            (20..scene.width).any(|x| (0..scene.height).any(|y| open.get_pixel(x, y).0[3] > 0)),
            "{name}: the open glyph reaches past the cut"
        );
    }
}

/// The glyphs a clip case draws at `scale`, its rows open (see
/// [`common::clip_rows`]), row 4 zoomed 1.5x under row 2.
///
/// The spread: rasters on the viewport's own row (the normal path, but
/// under [`Clip::Turned`]), on the zoomed row (the transformed path, its
/// strip clamped to the box) and on the turned row (the strip not clamped,
/// the clip share alone cutting it), across each edge, at a corner, wholly
/// inside and wholly outside.
///
/// The slivers: solid 2 x 2 texel rasters at each edge of the case's
/// device box. Two snapped ones on the viewport's row cross the edge by a
/// fraction of a pixel, one ending just past it and one starting on the
/// pixel edge just outside it. One more sits on the pixel the edge
/// crosses, where only the vertex stage's drop or inside margin decides
/// whether that pixel is cut; a strip the stage drops, or does not cut,
/// there shows. It is on a row zoomed 1.375x under the viewport's (the
/// transformed path, whose raster box keeps its fraction): on the normal
/// path a raster's corner is a whole pixel, snapped or not, and every
/// pixel it draws lies wholly on one side of a margin's test.
fn clip_matrix(scale: f32, clip: Clip, slivers: bool) -> GlyphScene {
    let mut scene = GlyphScene::new(
        (100.0 * scale) as u32,
        (64.0 * scale) as u32,
        scale,
        common::root_row(scale, 0.0, 0.0),
    );
    scene.rows.extend(clip_rows(clip, false));
    let zoomed = row(scene.rows.len() as u32);
    scene
        .rows
        .push(RowLocal::new(Some(row(2)), RowKind::Affine).with_affine([
            [1.5, 0.0],
            [0.0, 1.5],
            [78.0, 46.0],
        ]));
    let [plain, turned] = clip_targets(clip);
    let snap = |glyph: GlyphRec| glyph.with_common_flags(flags::SNAP);
    if slivers {
        let mut cut = scene.rows.clone();
        cut.splice(1..4, clip_rows(clip, true));
        let resolved = common::resolve_rows(&cut)[plain.get() as usize];
        let [[s, _], _, [tx, ty]] = resolved.affine;
        let [x0, y0, x1, y1] = resolved.clip_box;
        let slot = scene.add(Raster::solid(2, 2, [0, -2], 255), 9);
        // A raster whose top-left corner is at device (x, y), on the
        // viewport's row (snapped) or on a row `zoom` times it.
        let on = |row: RowIndex, zoom: f32, x: f32, y: f32| {
            let origin = [(x - tx) / (s * zoom), (y + 2.0 * zoom - ty) / (s * zoom)];
            GlyphRec::new(origin, slot, Paint::slot(1), row)
        };
        let at = |x: f32, y: f32| snap(on(plain, 1.0, x, y));
        // The zoomed raster's box is 2.75 device pixels a side: no pixel
        // centre on its edges, where a box crossing a pixel by a fraction
        // keeps that fraction.
        const ZOOM: f32 = 1.375;
        let margin_row = row(scene.rows.len() as u32);
        scene
            .rows
            .push(RowLocal::new(Some(plain), RowKind::Affine).with_affine([
                [ZOOM, 0.0],
                [0.0, ZOOM],
                [0.0, 0.0],
            ]));
        let free = |x: f32, y: f32| on(margin_row, ZOOM, x, y);
        let (low_x, low_y) = (x0.floor(), y0.floor());
        let (high_x, high_y) = (x1.ceil(), y1.ceil());
        let across = |t: f32| (x0 + (x1 - x0) * t).floor();
        let down = |t: f32| (y0 + (y1 - y0) * t).floor();
        // Zoomed, along one axis: the start of a raster on the pixel
        // `edge` crosses, halfway between the edge and that pixel's centre.
        // The transformed path draws a pixel whose centre lies in the
        // raster's box, so the pixel draws exactly when the box reaches its
        // centre. Where the edge is past the centre the box ends there,
        // and the drop margin alone keeps it; where the edge is before the
        // centre the box starts there, and the inside margin alone cuts
        // it.
        let near = |edge: f32| {
            let middle = (edge + edge.floor() + 0.5) * 0.5;
            if edge.fract() > 0.5 {
                middle - 2.0 * ZOOM
            } else {
                middle
            }
        };
        scene.segments.push(Run::Glyphs(vec![
            at(low_x - 1.0, down(0.3)),
            at(low_x, down(0.6)),
            at(high_x - 1.0, down(0.3)),
            at(high_x - 2.0, down(0.6)),
            at(across(0.3), low_y - 1.0),
            at(across(0.6), low_y),
            at(across(0.3), high_y - 1.0),
            at(across(0.6), high_y - 2.0),
        ]));
        // A run is on one row: the zoomed ones are a run of their own.
        scene.segments.push(Run::Glyphs(vec![
            free(near(x0), down(0.45)),
            free(near(x1), down(0.45)),
            free(across(0.45), near(y0)),
            free(across(0.45), near(y1)),
        ]));
        return scene;
    }
    let mut rng = Rng(0xc11d);
    // A `w` x `h` point raster at the scale whose origin is its
    // bottom-left corner, at `origin` on `on`.
    let mut glyph = |w: f32, h: f32, origin: [f32; 2], paint: Paint, on: RowIndex| {
        let (w, h) = ((w * scale) as u16, (h * scale) as u16);
        let slot = scene.add(Raster::random(&mut rng, w, h, [0, -(h as i16)]), 7);
        GlyphRec::new(origin, slot, paint, on)
    };
    let literal = |r, g, b, a| Paint::Literal(Color::rgba(r, g, b, a));
    // Top-left corners in points: (4, 20) and (20, 18) across the left
    // edges, (40, 0) the top, (30, 44) the bottom, (50, 30) inside the
    // wider boxes and across the nested one's right and bottom, and
    // (2.25, 46.5), unsnapped, at a corner.
    let plain_run = vec![
        snap(glyph(14.0, 16.0, [4.0, 36.0], Paint::slot(1), plain)),
        snap(glyph(14.0, 16.0, [20.0, 34.0], Paint::slot(3), plain)),
        snap(glyph(
            14.0,
            16.0,
            [40.0, 16.0],
            literal(250, 120, 40, 230),
            plain,
        )),
        snap(glyph(14.0, 16.0, [30.0, 60.0], Paint::slot(2), plain)),
        snap(glyph(
            14.0,
            16.0,
            [50.0, 46.0],
            literal(90, 220, 140, 255),
            plain,
        )),
        glyph(14.0, 16.0, [2.25, 62.5], Paint::slot(1), plain),
    ];
    let turned_run = vec![snap(glyph(
        20.0,
        16.0,
        [-10.0, 8.0],
        Paint::slot(1),
        turned,
    ))];
    // 12 x 12 points across the wider boxes' bottoms (and the fractional
    // one's right), and across the nested one's right.
    let zoomed_run = vec![
        snap(glyph(8.0, 8.0, [0.0, 8.0], Paint::slot(2), zoomed)),
        snap(glyph(
            8.0,
            8.0,
            [-14.0, -16.0],
            literal(40, 60, 250, 200),
            zoomed,
        )),
    ];
    for run in [plain_run, turned_run, zoomed_run] {
        scene.segments.push(Run::Glyphs(run));
    }
    scene
}

/// Glyphs cut by a viewport's device box, at 1x and 2x, in each clip case
/// of [`common::clip_rows`]: [`clip_matrix`]'s spread, and its slivers
/// where the box is on the frame and the rows are not turned. Each frame
/// matches the oracle's
/// exactly, and each texel is the open frame's times the pixel's share of
/// the box.
#[test]
fn glyphs_are_cut_to_their_rows_clip_as_the_oracle_cuts_them() {
    let shared = common::shared();
    let mut all = kui_oracle::OracleReport {
        passed: true,
        ..kui_oracle::OracleReport::default()
    };
    for scale in [1.0f32, 2.0] {
        for clip in CLIPS {
            for slivers in [false, true] {
                // The slivers are placed on an unturned row inside the frame.
                if slivers && (!clip.draws() || clip == Clip::Turned) {
                    continue;
                }
                let set = if slivers { "slivers" } else { "spread" };
                let name = format!("clipped glyphs ({set}), {clip:?} at {scale}x");
                let mut scene = clip_matrix(scale, clip, slivers);
                let open = scene.render_on(&shared);
                scene.rows.splice(1..4, clip_rows(clip, true));
                let cut = scene.render_on(&shared);
                let oracle = scene.oracle();
                let report = oracle.compare(&cut, OracleTolerance::EXACT);
                println!("{name}: {report}");
                all.merge(&report);
                assert_eq!(
                    oracle.image().pixels().any(|p| p.0[3] > 0),
                    clip.draws(),
                    "{name}: the oracle's frame"
                );
                let clip_box = common::resolve_rows(&scene.rows)[4].clip_box;
                assert_cut(&name, &open, &cut, clip_box, clip.draws());
            }
        }
    }
    println!("clipped glyphs, every case: {all}");
    assert!(all.passed, "clipped glyphs: {all}");
}

/// The seeds of the clip fuzz every run takes. `KUI_CLIP_FUZZ_CASES` sets
/// how many cases each runs (16 by default; raise it for a longer run),
/// and `KUI_CLIP_FUZZ_SEED` runs the one case of that seed alone: a failing
/// case prints its seed.
const CLIP_FUZZ_SEEDS: [u64; 3] = [0xf385_c11d_0001, 0xf385_c11d_0002, 0xf385_c11d_0003];

/// The zoom of the clip fuzz's transformed slivers' row: a raster box 2.75
/// device pixels a side, so no pixel centre lies on its edges.
const FUZZ_ZOOM: f32 = 1.375;

/// One clip fuzz case from `seed`, its viewports cut (`cut`) or open (their
/// boxes empty, so they clip nothing; every row keeps its affine).
///
/// On a 116 x 80 point frame at 1x or 2x: a viewport whose edges fall at
/// random fractions of a point, scrolled by a random fraction half the
/// time (F-310 draws it by whole device pixels), with a second viewport
/// inside it a third of the time (the two boxes always overlap). At each
/// edge of the innermost device box, at random places along it: two
/// snapped 2 x 2 rasters crossing it (one ending a fraction past it, one
/// starting on the pixel edge just outside it); a raster on a row zoomed
/// [`FUZZ_ZOOM`] times (the transformed path, whose box keeps its fraction)
/// on the pixel the edge crosses, where the vertex stage's drop or inside
/// margin alone decides that pixel; a snapped hard quad crossing it by a
/// random number of whole pixels; and a snapped hard quad and a snapped
/// raster 14 pixels across it, coming in from outside by 1 to 3 whole
/// pixels, whose centres lie outside the box (the drop test reads their
/// whole extent).
///
/// Its rows are on the axes at positive scales. Turned rows, lines,
/// viewports that share no point and faded ancestors are F-311's clip
/// tests' (oracle_clips.rs and `clip_matrix` here).
fn clip_fuzz_case(seed: u64, cut: bool) -> (GlyphScene, String) {
    let mut pick = Rng(seed | 1);
    // A fraction of a point, any of 10,000.
    let fraction = |pick: &mut Rng| pick.below(10_000) as f32 / 10_000.0;
    let scale = [1.0f32, 2.0][(seed % 2) as usize];
    let outer = [
        18.0 + pick.below(26) as f32 + fraction(&mut pick),
        18.0 + pick.below(8) as f32 + fraction(&mut pick),
        68.0 + pick.below(26) as f32 + fraction(&mut pick),
        50.0 + pick.below(8) as f32 + fraction(&mut pick),
    ];
    let offset = if pick.below(2) == 0 {
        [0.0, 0.0]
    } else {
        [
            3.0 * fraction(&mut pick) - 1.5,
            3.0 * fraction(&mut pick) - 1.5,
        ]
    };
    let nested = pick.below(3) == 0;
    let inner_box = [
        outer[0] + 10.0 * fraction(&mut pick) - 4.0,
        outer[1] + 10.0 * fraction(&mut pick) - 4.0,
        outer[2] - 10.0 * fraction(&mut pick) + 4.0,
        outer[3] - 10.0 * fraction(&mut pick) + 4.0,
    ];
    let name = format!(
        "clip fuzz case {seed:#x} ({scale}x, box {outer:?}, offset {offset:?}, nested {})",
        if nested {
            format!("{inner_box:?}")
        } else {
            "no".to_owned()
        }
    );
    let mut scene = GlyphScene::new(
        (116.0 * scale) as u32,
        (80.0 * scale) as u32,
        scale,
        common::root_row(scale, 0.0, 0.0),
    );
    let view = |params: [f32; 4]| if cut { params } else { [0.0; 4] };
    let mut viewport =
        RowLocal::new(Some(row(0)), RowKind::Scroll).with_translation(offset[0], offset[1]);
    viewport.params = view(outer);
    scene.rows.push(viewport);
    let inner = if nested {
        let mut second = RowLocal::new(Some(row(1)), RowKind::Scroll);
        second.params = view(inner_box);
        scene.rows.push(second);
        row(2)
    } else {
        row(1)
    };
    let zoomed = row(scene.rows.len() as u32);
    scene
        .rows
        .push(RowLocal::new(Some(inner), RowKind::Affine).with_affine([
            [FUZZ_ZOOM, 0.0],
            [0.0, FUZZ_ZOOM],
            [0.0, 0.0],
        ]));
    // Where the records go: the innermost row's device box, cut.
    let mut cut_rows = scene.rows.clone();
    cut_rows[1].params = outer;
    if nested {
        cut_rows[2].params = inner_box;
    }
    let resolved = common::resolve_rows(&cut_rows)[inner.get() as usize];
    clip_fuzz_edges(
        &mut scene,
        &mut pick,
        [inner, zoomed],
        resolved.affine,
        resolved.clip_box,
    );
    (scene, name)
}

/// The clip fuzz's records at each edge of `clip_box` ([`clip_fuzz_case`]
/// says which), on `inner` (whose world affine is `affine`) and on
/// `zoomed`, its child [`FUZZ_ZOOM`] times it.
fn clip_fuzz_edges(
    scene: &mut GlyphScene,
    pick: &mut Rng,
    [inner, zoomed]: [RowIndex; 2],
    affine: [[f32; 2]; 3],
    clip_box: [f32; 4],
) {
    let [[unit, _], _, [tx, ty]] = affine;
    let [x0, y0, x1, y1] = clip_box;
    let slot = scene.add(Raster::solid(2, 2, [0, -2], 255), 5);
    let wide = scene.add(Raster::solid(14, 2, [0, -2], 255), 5);
    let tall = scene.add(Raster::solid(2, 14, [0, -14], 255), 5);
    // The origin of a raster `height` pixels tall whose top-left corner is
    // at device (x, y) on a row `zoom` times the innermost one.
    let origin = |zoom: f32, height: f32, x: f32, y: f32| {
        [
            (x - tx) / (unit * zoom),
            (y + height * zoom - ty) / (unit * zoom),
        ]
    };
    let snapped = |x: f32, y: f32| {
        GlyphRec::new(origin(1.0, 2.0, x, y), slot, Paint::slot(1), inner)
            .with_common_flags(flags::SNAP)
    };
    let free =
        |x: f32, y: f32| GlyphRec::new(origin(FUZZ_ZOOM, 2.0, x, y), slot, Paint::slot(1), zoomed);
    // The 14 x 2 raster (`across` an x edge) or the 2 x 14 one, snapped.
    let long = |across: bool, x: f32, y: f32| {
        let (raster, height) = if across { (wide, 2.0) } else { (tall, 14.0) };
        GlyphRec::new(origin(1.0, height, x, y), raster, Paint::slot(1), inner)
            .with_common_flags(flags::SNAP)
    };
    let (low_x, low_y, high_x, high_y) = (x0.floor(), y0.floor(), x1.ceil(), y1.ceil());
    let mut snaps = Vec::new();
    let mut frees = Vec::new();
    let mut quads = Vec::new();
    let quad = |device: [f32; 4], fill: u16| {
        let [left, top, right, bottom] = device;
        let rect = [
            (left - tx) / unit,
            (top - ty) / unit,
            (right - tx) / unit,
            (bottom - ty) / unit,
        ];
        QuadRec::new(rect, Paint::slot(fill), inner).with_common_flags(flags::SNAP)
    };
    let reach = |n: u64| 1.0 + n as f32;
    for side in 0..4 {
        let (a, b, c) = (
            fuzz_along(pick, y0, y1),
            fuzz_along(pick, x0, x1),
            pick.below(3),
        );
        // How far the 14-pixel quad and raster come in.
        let (quad_in, glyph_in) = (reach(pick.below(3)), reach(pick.below(3)));
        match side {
            0 => {
                snaps.extend([snapped(low_x - 1.0, a), snapped(low_x, a + 3.0)]);
                snaps.push(long(true, low_x + glyph_in - 14.0, a + 15.0));
                frees.push(free(fuzz_near(x0), a + 6.0));
                quads.push(quad([low_x - reach(c), a + 9.0, low_x + 2.0, a + 11.0], 2));
                quads.push(quad(
                    [low_x + quad_in - 14.0, a + 12.0, low_x + quad_in, a + 14.0],
                    3,
                ));
            }
            1 => {
                snaps.extend([snapped(high_x - 1.0, a), snapped(high_x - 2.0, a + 3.0)]);
                snaps.push(long(true, high_x - glyph_in, a + 15.0));
                frees.push(free(fuzz_near(x1), a + 6.0));
                quads.push(quad(
                    [high_x - 2.0, a + 9.0, high_x + reach(c), a + 11.0],
                    3,
                ));
                quads.push(quad(
                    [
                        high_x - quad_in,
                        a + 12.0,
                        high_x - quad_in + 14.0,
                        a + 14.0,
                    ],
                    2,
                ));
            }
            2 => {
                snaps.extend([snapped(b, low_y - 1.0), snapped(b + 3.0, low_y)]);
                snaps.push(long(false, b + 15.0, low_y + glyph_in - 14.0));
                frees.push(free(b + 6.0, fuzz_near(y0)));
                quads.push(quad([b + 9.0, low_y - reach(c), b + 11.0, low_y + 2.0], 2));
                quads.push(quad(
                    [b + 12.0, low_y + quad_in - 14.0, b + 14.0, low_y + quad_in],
                    3,
                ));
            }
            _ => {
                snaps.extend([snapped(b, high_y - 1.0), snapped(b + 3.0, high_y - 2.0)]);
                snaps.push(long(false, b + 15.0, high_y - glyph_in));
                frees.push(free(b + 6.0, fuzz_near(y1)));
                quads.push(quad(
                    [b + 9.0, high_y - 2.0, b + 11.0, high_y + reach(c)],
                    3,
                ));
                quads.push(quad(
                    [
                        b + 12.0,
                        high_y - quad_in,
                        b + 14.0,
                        high_y - quad_in + 14.0,
                    ],
                    2,
                ));
            }
        }
    }
    scene.segments.push(Run::Quads(quads));
    scene.segments.push(Run::Glyphs(snaps));
    scene.segments.push(Run::Glyphs(frees));
}

/// A whole place along an edge from `low` to `high` where a column of the
/// clip fuzz's slivers, 18 pixels long, fits a pixel in from each end (or
/// at the start, on a box too short for it).
fn fuzz_along(pick: &mut Rng, low: f32, high: f32) -> f32 {
    let span = (high.ceil() - low.floor() - 21.0).max(1.0);
    low.floor() + 1.0 + (span * pick.unit()).floor()
}

/// As `clip_matrix`'s: where a box [`FUZZ_ZOOM`] times 2 pixels a side
/// starts on the pixel `edge` crosses, so that it starts or ends halfway
/// between the edge and that pixel's centre.
fn fuzz_near(edge: f32) -> f32 {
    let middle = (edge + edge.floor() + 0.5) * 0.5;
    if edge.fract() > 0.5 {
        middle - 2.0 * FUZZ_ZOOM
    } else {
        middle
    }
}

/// Each seed of the clip fuzz: the case's frame matches the oracle's
/// exactly, and each of its texels is the open frame's times the pixel's
/// share of the innermost box (the box's edge crosses drawn pixels).
fn clip_fuzz_one(shared: &Arc<DeviceShared>, seed: u64) {
    let (cut, name) = clip_fuzz_case(seed, true);
    let (open, _) = clip_fuzz_case(seed, false);
    let frame = cut.render_on(shared);
    let report = cut.oracle().compare(&frame, OracleTolerance::EXACT);
    assert!(
        report.passed,
        "{name}: {report} (run this case alone: KUI_CLIP_FUZZ_SEED={seed:#x})"
    );
    let inner = cut.rows.len() - 2;
    let clip_box = common::resolve_rows(&cut.rows)[inner].clip_box;
    let open = open.render_on(shared);
    assert_cut(
        &format!("{name} (run this case alone: KUI_CLIP_FUZZ_SEED={seed:#x})"),
        &open,
        &frame,
        clip_box,
        true,
    );
}

#[test]
fn a_seeded_fuzz_of_clip_boxes_cuts_as_the_oracle_does() {
    let shared = common::shared();
    let parse = |text: &str| match text.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    };
    if let Some(seed) = std::env::var("KUI_CLIP_FUZZ_SEED")
        .ok()
        .and_then(|text| parse(&text))
    {
        clip_fuzz_one(&shared, seed);
        return;
    }
    let cases: u64 = std::env::var("KUI_CLIP_FUZZ_CASES")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(16);
    for base in CLIP_FUZZ_SEEDS {
        let mut seeds = Rng(base);
        for _ in 0..cases {
            clip_fuzz_one(&shared, seeds.next());
        }
    }
    println!("clip fuzz: {} cases", cases * CLIP_FUZZ_SEEDS.len() as u64);
}

#[test]
fn row_opacity_multiplies_coverage() {
    let mut scene = GlyphScene::new(48, 24, 1.0, common::root_row(1.0, 0.0, 0.0));
    let mut faded = scene.rows[0];
    faded.opacity = 0.5;
    scene.rows.push(faded);
    let slot = scene.add(Raster::solid(8, 8, [0, -8], 204), 1);
    let white = Paint::Literal(Color::rgb(255, 255, 255));
    scene.segments.push(Run::Glyphs(vec![GlyphRec::new(
        [4.0, 12.0],
        slot,
        white,
        row(0),
    )]));
    scene.segments.push(Run::Glyphs(vec![GlyphRec::new(
        [24.0, 12.0],
        slot,
        white,
        row(1),
    )]));
    let image = scene.render_on(&common::shared());
    // 204 / 255 = 0.8 coverage; times 0.5 opacity: 0.4.
    assert_eq!(image.get_pixel(6, 8).0[3], 204);
    assert_eq!(image.get_pixel(26, 8).0[3], 102);
    let report = scene.oracle().compare(&image, OracleTolerance::EXACT);
    assert!(report.passed, "{report}");
}

#[test]
fn a_slot_write_takes_full_damage_and_a_quad_change_does_not() {
    let shared = common::shared();
    let mut scene = GlyphScene::new(96, 64, 1.0, common::root_row(1.0, 0.0, 0.0));
    let first = scene.add(Raster::solid(10, 10, [0, -10], 255), 1);
    let other = Raster::solid(6, 12, [1, -12], 180);
    scene.rasters.push(other);
    scene.segments.push(Run::Glyphs(vec![GlyphRec::new(
        [20.0, 30.0],
        first,
        Paint::slot(1),
        row(0),
    )]));
    scene.segments.push(Run::Quads(vec![QuadRec::new(
        [60.0, 40.0, 70.0, 50.0],
        Paint::slot(2),
        row(0),
    )]));
    scene.fill(&shared);
    let mut window = WindowRenderer::new(&shared, scene.config());
    let mut whole = WindowRenderer::new(&shared, scene.config());
    let targets = [0, 1].map(|_| RetainedTarget::new(&shared, scene.width, scene.height));
    let full = scene.full();
    window.apply(&full);
    whole.apply(&full);
    assert_eq!(
        window.render(&targets[0]).outcome,
        Outcome::Full,
        "the first frame"
    );
    // A quad moved: damage-limited, the positive control.
    let mut delta = FrameDelta::new();
    scene.segments[1] = Run::Quads(vec![QuadRec::new(
        [62.0, 40.0, 72.0, 50.0],
        Paint::slot(2),
        row(0),
    )]);
    scene.write_segment(&mut delta, 1);
    window.apply(&delta);
    whole.apply(&delta);
    assert!(
        matches!(window.render(&targets[0]).outcome, Outcome::Damaged(_)),
        "a quad change stays damage-limited"
    );
    // The glyph's slot shows another raster: its records do not change,
    // the slot table does, and the whole picture is redrawn.
    let mut delta = FrameDelta::new();
    delta
        .assign_slot(first.reused(), scene.key(1))
        .expect("a glyph slot");
    scene.segments[0] = Run::Glyphs(vec![GlyphRec::new(
        [20.0, 30.0],
        first.reused(),
        Paint::slot(1),
        row(0),
    )]);
    // The slot shows raster 1 now: the run's bounds are its box.
    scene.slots[0] = (first.reused().generation(), 1);
    let mut moved = FrameDelta::new();
    scene.write_segment(&mut moved, 0);
    window.apply(&delta);
    whole.apply(&delta);
    let report = window.apply(&FrameDelta::new());
    assert_eq!(report.slot_bytes, 0, "a steady apply writes no entry");
    assert_eq!(
        window.render(&targets[0]).outcome,
        Outcome::Full,
        "a slot write"
    );
    whole.render_full(&targets[1]);
    let [a, b] = targets.each_ref().map(|t| t.read_pixels(&shared));
    assert_eq!(
        differing(&a, &b),
        0,
        "the damaged window draws what the whole one does"
    );
    // The old generation's record now draws nothing; the new one draws
    // the second raster, and records rewritten alone damage only their
    // rects.
    window.apply(&moved);
    whole.apply(&moved);
    assert!(matches!(
        window.render(&targets[0]).outcome,
        Outcome::Damaged(_)
    ));
    whole.render_full(&targets[1]);
    let [a, b] = targets.each_ref().map(|t| t.read_pixels(&shared));
    assert_eq!(differing(&a, &b), 0);
    assert!(a.chunks(4).any(|p| p[3] > 0));
}

/// Quads and glyphs stacked over one spot take a layer each, so one pass
/// draws quad, glyph, quad, glyph...: it sets the slotted group once,
/// before its first glyph draw, and the quads after it draw with the quad
/// pipelines over both groups, so it stays bound and the pass switches
/// group sets once. The picture is the oracle's, and wgpu (whose errors
/// panic) accepts it. A damaged frame's pass over two rects, each with
/// both kinds, sets it once and draws what a whole redraw does; a frame
/// with no glyph sets none.
#[test]
fn a_pass_sets_the_slotted_group_once_before_its_first_glyph() {
    let shared = common::shared();
    let mut scene = GlyphScene::new(96, 64, 1.0, common::root_row(1.0, 0.0, 0.0));
    let solid = scene.add(Raster::solid(10, 10, [0, -10], 200), 1);
    // Two stacks apart: four pairs from x = 16, two from x = 64.
    for x in [16.0, 22.0, 28.0, 34.0, 64.0, 70.0] {
        scene.segments.push(Run::Quads(vec![QuadRec::new(
            [x, 20.0, x + 12.0, 34.0],
            Paint::slot(2),
            row(0),
        )]));
        scene.segments.push(Run::Glyphs(vec![GlyphRec::new(
            [x + 3.0, 32.0],
            solid,
            Paint::slot(3),
            row(0),
        )]));
    }
    let report = scene.compare("interleaved", OracleTolerance::EXACT);
    assert!(report.passed, "interleaved: {report}");
    scene.fill(&shared);
    let mut window = WindowRenderer::new(&shared, scene.config());
    let mut whole = WindowRenderer::new(&shared, scene.config());
    let target = RetainedTarget::new(&shared, scene.width, scene.height);
    let fresh = RetainedTarget::new(&shared, scene.width, scene.height);
    window.apply(&scene.full());
    whole.apply(&scene.full());
    let drawn = window.render(&target);
    assert_eq!(drawn.outcome, Outcome::Full);
    assert_eq!(drawn.draws, 8, "a draw a layer: quad, glyph, quad, ...");
    let encode = window.counters().encode;
    assert_eq!(encode.slotted_sets, 1, "one pass, one set");
    assert_eq!(encode.group_switches, 1, "one pass, one switch");
    // Each stack's first quad moved over its glyphs: the damaged pass
    // draws both kinds in both rects.
    let mut delta = FrameDelta::new();
    for (index, x) in [(0, 17.0), (8, 65.0)] {
        scene.segments[index] = Run::Quads(vec![QuadRec::new(
            [x, 20.0, x + 12.0, 34.0],
            Paint::slot(2),
            row(0),
        )]);
        scene.write_segment(&mut delta, index);
    }
    window.apply(&delta);
    whole.apply(&delta);
    let drawn = window.render(&target);
    assert_eq!(drawn.outcome, Outcome::Damaged(2));
    assert!(drawn.draws >= 6, "two fills and both kinds: {drawn:?}");
    let encode = window.counters().encode;
    assert_eq!(encode.slotted_sets, 2, "the damaged pass, once");
    assert_eq!(encode.group_switches, 2, "the damaged pass, once");
    whole.render_full(&fresh);
    let [a, b] = [&target, &fresh].map(|t| t.read_pixels(&shared));
    assert_eq!(
        differing(&a, &b),
        0,
        "the damaged pass draws what a whole one does"
    );
    // Quads alone: no pass sets the group.
    let mut quads = WindowRenderer::new(&shared, scene.config());
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    scene.write_segment(&mut full, 0);
    scene.write_segment(&mut full, 2);
    full.write_row(PropId::new(0, 0).expect("small"), scene.rows[0]);
    full.write_palette(0, &scene.palette).expect("fits");
    quads.apply(&full);
    assert!(quads.render_full(&target).draws > 0);
    let encode = quads.counters().encode;
    assert_eq!(encode.slotted_sets, 0, "no glyph, no set");
    assert_eq!(encode.group_switches, 0, "no glyph, no switch");
}

/// Two effect barriers split a frame into three passes: quad then glyph,
/// glyph then quad, quads alone. Each pass that draws a glyph sets the
/// slotted group once (the second right after its first pipeline), the
/// last sets none, and the picture is the oracle's (effects draw nothing).
/// Only the first pass switches group sets: the second starts with the
/// glyph's. A damaged frame over the first two passes' stacks does the
/// same in its passes, and draws what a whole redraw does.
#[test]
fn each_pass_with_a_glyph_sets_the_slotted_group() {
    let shared = common::shared();
    let mut scene = GlyphScene::new(96, 64, 1.0, common::root_row(1.0, 0.0, 0.0));
    let solid = scene.add(Raster::solid(10, 10, [0, -10], 200), 1);
    let quad = |x: f32| {
        Run::Quads(vec![QuadRec::new(
            [x, 20.0, x + 12.0, 34.0],
            Paint::slot(2),
            row(0),
        )])
    };
    let glyph = |x: f32| {
        Run::Glyphs(vec![GlyphRec::new(
            [x + 3.0, 32.0],
            solid,
            Paint::slot(3),
            row(0),
        )])
    };
    // Segments 2 and 5 are the barriers, written below; their runs here
    // stand empty for the oracle.
    scene.segments = vec![
        quad(10.0),
        glyph(10.0),
        Run::Quads(Vec::new()),
        glyph(40.0),
        quad(40.0),
        Run::Quads(Vec::new()),
        quad(70.0),
    ];
    let report = scene.compare("barriers", OracleTolerance::EXACT);
    assert!(report.passed, "barriers: {report}");
    scene.fill(&shared);
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    for index in 0..scene.segments.len() {
        if index == 2 || index == 5 {
            let mut segment = delta.begin_segment(header(index));
            segment.push(&[EffectRec::new([0.0, 0.0, 8.0, 8.0], 0, 0, row(0))]);
            segment.finish();
        } else {
            scene.write_segment(&mut delta, index);
        }
    }
    for (index, local) in scene.rows.iter().enumerate() {
        delta.write_row(PropId::new(index as u32, 0).expect("small"), *local);
    }
    delta.write_palette(0, &scene.palette).expect("fits");
    scene.assign(&mut delta);
    let mut window = WindowRenderer::new(&shared, scene.config());
    let mut whole = WindowRenderer::new(&shared, scene.config());
    let target = RetainedTarget::new(&shared, scene.width, scene.height);
    let fresh = RetainedTarget::new(&shared, scene.width, scene.height);
    window.apply(&delta);
    whole.apply(&delta);
    let drawn = window.render(&target);
    assert_eq!(drawn.outcome, Outcome::Full);
    assert_eq!(drawn.effect_barriers, 2, "three passes");
    assert_eq!(drawn.draws, 5);
    let encode = window.counters().encode;
    assert_eq!(
        encode.slotted_sets, 2,
        "the two passes that draw a glyph, once each"
    );
    assert_eq!(encode.group_switches, 1, "the first pass's glyph");
    let report = scene
        .oracle()
        .compare(&read_image(&shared, &target), OracleTolerance::EXACT);
    assert!(report.passed, "barriers, drawn in passes: {report}");
    // The first two passes' quads moved over their glyphs: two rects, one
    // in each of those passes.
    let mut delta = FrameDelta::new();
    for (index, x) in [(0, 11.0), (4, 41.0)] {
        scene.segments[index] = quad(x);
        scene.write_segment(&mut delta, index);
    }
    window.apply(&delta);
    whole.apply(&delta);
    let drawn = window.render(&target);
    assert_eq!(drawn.outcome, Outcome::Damaged(2));
    let encode = window.counters().encode;
    assert_eq!(
        encode.slotted_sets, 4,
        "each damaged pass with a glyph, once"
    );
    assert_eq!(encode.group_switches, 2, "the first damaged pass's glyph");
    whole.render_full(&fresh);
    let [a, b] = [&target, &fresh].map(|t| t.read_pixels(&shared));
    assert_eq!(
        differing(&a, &b),
        0,
        "the damaged passes draw what a whole redraw does"
    );
}

/// Twelve glyphs on a window whose glyph slab retains 4 at first: the slab
/// grows, the slotted group binds the grown buffer, and every glyph draws
/// as on a window whose slab held them from the start.
#[test]
fn a_glyph_slab_that_grows_draws_from_the_grown_buffer() {
    let shared = common::shared();
    let mut scene = GlyphScene::new(96, 64, 1.0, common::root_row(1.0, 0.0, 0.0));
    let solid = scene.add(Raster::solid(6, 6, [0, -6], 220), 1);
    let glyphs: Vec<GlyphRec> = (0..12)
        .map(|at| {
            let at_x = 8.0 + 7.0 * (at % 6) as f32;
            let at_y = 20.0 + 10.0 * (at / 6) as f32;
            GlyphRec::new([at_x, at_y], solid, Paint::slot(1), row(0))
        })
        .collect();
    scene.segments.push(Run::Quads(vec![QuadRec::new(
        [2.0, 2.0, 90.0, 50.0],
        Paint::slot(2),
        row(0),
    )]));
    scene.segments.push(Run::Glyphs(glyphs));
    scene.fill(&shared);
    let drawn = |max_glyphs| {
        let config = WindowConfig {
            max_glyphs,
            transient_records: 4,
            ..scene.config()
        };
        let mut window = WindowRenderer::new(&shared, config);
        let target = RetainedTarget::new(&shared, scene.width, scene.height);
        window.apply(&scene.full());
        window.render_full(&target);
        (target.read_pixels(&shared), window.counters().store)
    };
    let (grown, grown_store) = drawn(4);
    let (fits, fits_store) = drawn(64);
    assert_eq!(
        (grown_store.slab_grows, grown_store.not_drawn),
        (1, 0),
        "{grown_store:?}"
    );
    assert_eq!((fits_store.slab_grows, fits_store.not_drawn), (0, 0));
    assert_eq!(
        differing(&grown, &fits),
        0,
        "the grown slab draws every glyph"
    );
    let report = scene.compare("grown", OracleTolerance::EXACT);
    assert!(report.passed, "grown: {report}");
}

#[test]
fn a_new_glyph_damages_its_run_and_a_late_landing_redraws_whole() {
    // A slot first assigned in a delta changes only the records that delta
    // writes (a new slot is given only to a run being recorded), so a new
    // glyph whose raster is resident damages its run's bounds alone. One
    // whose raster is not in the heap draws nothing at first (no raster
    // worker here: nothing is waited for); when it lands, at a later apply
    // of an empty delta, its run shows a raster no record of that delta
    // wrote, and the frame is redrawn whole. So is one that overwrites a
    // shown slot beside a new glyph. A reference window redraws whole
    // every frame; the two must agree.
    let shared = common::shared();
    let mut scene = GlyphScene::new(96, 64, 1.0, common::root_row(1.0, 0.0, 0.0));
    scene.segments.push(Run::Quads(vec![QuadRec::new(
        [60.0, 40.0, 70.0, 50.0],
        Paint::slot(2),
        row(0),
    )]));
    let mut window = WindowRenderer::new(&shared, scene.config());
    let mut whole = WindowRenderer::new(&shared, scene.config());
    let targets = [0, 1].map(|_| RetainedTarget::new(&shared, scene.width, scene.height));
    let full = scene.full();
    window.apply(&full);
    whole.apply(&full);
    assert_eq!(window.render(&targets[0]).outcome, Outcome::Full);
    let mut frame = |delta: &FrameDelta, window: &mut WindowRenderer| {
        let applied = window.apply(delta);
        whole.apply(delta);
        let outcome = window.render(&targets[0]).outcome;
        whole.render_full(&targets[1]);
        let [a, b] = targets.each_ref().map(|t| t.read_pixels(&shared));
        assert_eq!(differing(&a, &b), 0, "{outcome:?}: the windows differ");
        (applied.slot_bytes, outcome, b)
    };
    let lit = |pixels: &[u8], x: usize, y: usize| pixels[(y * 96 + x) * 4 + 3] > 0;
    let glyph = |scene: &mut GlyphScene, raster: Raster, origin: [f32; 2]| {
        let slot = scene.add(raster, 1);
        scene.segments.push(Run::Glyphs(vec![GlyphRec::new(
            origin,
            slot,
            Paint::slot(1),
            row(0),
        )]));
        let mut delta = FrameDelta::new();
        scene.write_segment(&mut delta, scene.segments.len() - 1);
        delta
            .assign_slot(slot, scene.key(scene.rasters.len() - 1))
            .expect("a glyph slot");
        (slot, delta)
    };
    let place = |scene: &GlyphScene, n: usize| {
        shared
            .fill_glyph(scene.key(n), &scene.rasters[n].raster())
            .expect("room");
    };
    // A new glyph, its raster resident: its run's damage.
    let (first, delta) = glyph(&mut scene, Raster::solid(8, 8, [0, -8], 255), [20.0, 30.0]);
    place(&scene, 0);
    let (bytes, outcome, pixels) = frame(&delta, &mut window);
    assert_eq!(bytes, 16);
    assert!(matches!(outcome, Outcome::Damaged(_)), "{outcome:?}");
    assert!(lit(&pixels, 24, 26), "the glyph draws");
    // A new glyph whose raster is not in the heap: nothing yet, and its
    // run's damage.
    let (_, delta) = glyph(
        &mut scene,
        Raster::solid(6, 10, [0, -10], 255),
        [50.0, 30.0],
    );
    let (bytes, outcome, pixels) = frame(&delta, &mut window);
    assert_eq!(bytes, 0, "the empty slot stays as the slab holds it");
    assert!(matches!(outcome, Outcome::Damaged(_)), "{outcome:?}");
    assert!(!lit(&pixels, 53, 25), "not yet");
    let glyphs = window.counters().glyphs;
    assert_eq!(
        (
            glyphs.pending,
            glyphs.requested,
            glyphs.overflow,
            glyphs.waited
        ),
        (1, 1, 1, 0),
        "{glyphs:?}"
    );
    assert!(!window.wants_glyph_landing(), "nothing landed");
    // It lands: the next apply, of an empty delta, shows it everywhere.
    place(&scene, 1);
    assert!(window.wants_glyph_landing());
    let (bytes, outcome, pixels) = frame(&FrameDelta::new(), &mut window);
    assert_eq!(bytes, 16);
    assert_eq!(outcome, Outcome::Full, "a late landing");
    assert!(lit(&pixels, 53, 25), "it draws");
    assert!(!window.wants_glyph_landing());
    let glyphs = window.counters().glyphs;
    assert_eq!(
        (glyphs.pending, glyphs.landed, glyphs.late_frames),
        (0, 1, [1, 0, 0, 0, 0, 0]),
        "one apply late: {glyphs:?}"
    );
    // A new glyph and an overwrite of the first glyph's slot, at its next
    // generation: the first glyph's records draw nothing from then on.
    let (_, mut delta) = glyph(&mut scene, Raster::solid(5, 5, [0, -5], 255), [80.0, 20.0]);
    place(&scene, 2);
    delta
        .assign_slot(first.reused(), scene.key(2))
        .expect("a glyph slot");
    scene.slots[0] = (first.reused().generation(), 2);
    let (bytes, outcome, pixels) = frame(&delta, &mut window);
    assert_eq!(bytes, 32);
    assert_eq!(outcome, Outcome::Full, "an overwrite of a shown slot");
    assert!(!lit(&pixels, 24, 26) && lit(&pixels, 82, 17));
}

#[test]
fn a_slot_reassigned_while_the_gpu_draws_the_frame_before_is_staged() {
    common::busy_group();
    common::until_busy(a_slot_reassigned_once);
}

/// One try of
/// [`a_slot_reassigned_while_the_gpu_draws_the_frame_before_is_staged`]: `None`
/// when the busy pass had ended by its check.
fn a_slot_reassigned_once() -> Option<()> {
    // Frame n keeps the GPU busy, then shows raster 0 in slot 0. Frame n+1
    // assigns the slot to raster 1, at the next generation, while frame n
    // still runs: the slot entry's write is staged, so frame n still draws
    // raster 0 (an in-place write would leave its records' generation
    // stale, and it would draw nothing), and frame n+1 draws raster 1.
    let shared = common::shared();
    // As the fence test keeps the GPU busy: a 1024 x 1024 pass spinning
    // 20,000 times a pixel.
    let busy = common::busy_pipeline(&shared, 20_000);
    let mut scene = GlyphScene::new(1024, 1024, 1.0, common::root_row(1.0, 0.0, 0.0));
    let slot = scene.add(Raster::solid(40, 40, [0, -40], 255), 1);
    scene.rasters.push(Raster::solid(20, 30, [2, -30], 255));
    let glyph = |slot| {
        Run::Glyphs(vec![GlyphRec::new(
            [30.0, 90.0],
            slot,
            Paint::slot(1),
            row(0),
        )])
    };
    scene.segments.push(glyph(slot));
    scene.fill(&shared);
    let (width, height) = (scene.width, scene.height);
    let drawn = |pixels: Vec<u8>| {
        image::RgbaImage::from_raw(width, height, to_rgba(pixels)).expect("pixels")
    };
    let before = scene.oracle();
    let mut window = WindowRenderer::new(&shared, scene.config());
    let target = RetainedTarget::new(&shared, scene.width, scene.height);
    window.apply(&scene.full());
    window.render_full(&target);
    // The read waits for the first frame.
    let report = before.compare(&drawn(target.read_pixels(&shared)), OracleTolerance::EXACT);
    assert!(report.passed, "the first frame drew raster 0: {report}");
    assert!(
        window.begin_frame(),
        "the GPU is idle: frame n writes in place"
    );
    let lead = common::lead_busy(&shared, &busy, &target);
    window.render_full(&target);
    let frame_n = target.copy_out(&shared);
    let mut delta = FrameDelta::new();
    delta
        .assign_slot(slot.reused(), scene.key(1))
        .expect("a glyph slot");
    scene.segments[0] = glyph(slot.reused());
    scene.slots[0] = (slot.reused().generation(), 1);
    scene.write_segment(&mut delta, 0);
    let report = window.apply(&delta);
    if !common::running(&shared, &lead) {
        return None;
    }
    assert_eq!(report.slot_bytes, 16);
    window.render_full(&target);
    assert!(
        !report.in_place,
        "frame n was still running, so the slot write was staged"
    );
    assert_eq!(window.counters().upload.frames_staged, 1);
    let report = before.compare(&drawn(frame_n.read(&shared)), OracleTolerance::EXACT);
    assert!(report.passed, "frame n drew raster 0: {report}");
    let report = scene
        .oracle()
        .compare(&drawn(target.read_pixels(&shared)), OracleTolerance::EXACT);
    assert!(report.passed, "frame n+1 drew raster 1: {report}");
    Some(())
}

#[test]
fn a_fractional_row_offset_keeps_glyphs_on_the_device_grid() {
    // Binary coverage: a pixel is either a whole texel's colour or clear,
    // so any glyph drawn off the grid (blended, or a texel shifted) shows.
    let shared = common::shared();
    for scale in [1.0, 2.0] {
        let place = |dx: f32, dy: f32| {
            let mut rng = Rng(0x99);
            let mut scene = GlyphScene::new(96, 64, scale, common::root_row(scale, dx, dy));
            let mut glyphs = Vec::new();
            for k in 0..6 {
                let mut raster = Raster::random(&mut rng, 7, 9, [0, -9]);
                for byte in &mut raster.pixels {
                    *byte = if *byte > 127 { 255 } else { 0 };
                }
                let slot = scene.add(raster, 1);
                let origin = [
                    (4.0 + k as f32 * 12.3) / scale,
                    (20.0 + k as f32 * 3.6) / scale,
                ];
                glyphs.push(
                    GlyphRec::new(origin, slot, Paint::slot(1), row(0))
                        .with_common_flags(flags::SNAP),
                );
            }
            scene.segments.push(Run::Glyphs(glyphs));
            scene
        };
        for (dx, dy) in [(0.3, 0.7), (0.5, 0.25), (-0.4, 0.45)] {
            let scene = place(dx, dy);
            let image = scene.render_on(&shared);
            assert!(
                image.pixels().all(|p| p.0[3] == 0 || p.0[3] == 255),
                "{scale}x at {dx}, {dy}: a pixel off the grid"
            );
            let report = scene.oracle().compare(&image, OracleTolerance::EXACT);
            assert!(report.passed, "{scale}x at {dx}, {dy}: {report}");
        }
    }
}

/// Text on a Scroll row moved by `offset` points under a root of `scale`,
/// its viewport `view` (empty: none): a quad on whole points on a row
/// under the Scroll row, then 8 random rasters 7 x 9 points at the scale
/// on the Scroll row itself, along a line whose pen advances 11.3 points,
/// every other one unsnapped.
fn scrolled_text(scale: f32, offset: [f32; 2], view: [f32; 4]) -> GlyphScene {
    let mut scene = GlyphScene::new(
        (120.0 * scale) as u32,
        (64.0 * scale) as u32,
        scale,
        common::root_row(scale, 0.0, 0.0),
    );
    let mut scroll =
        RowLocal::new(Some(row(0)), RowKind::Scroll).with_translation(offset[0], offset[1]);
    scroll.params = view;
    scene.rows.push(scroll);
    scene
        .rows
        .push(RowLocal::new(Some(row(1)), RowKind::Opacity));
    scene.segments.push(Run::Quads(vec![QuadRec::new(
        [4.0, 35.0, 28.0, 45.0],
        Paint::slot(2),
        row(2),
    )]));
    let mut rng = Rng(0xf310);
    let (w, h) = ((7.0 * scale) as u16, (9.0 * scale) as u16);
    let glyphs = (0..8)
        .map(|k| {
            let slot = scene.add(Raster::random(&mut rng, w, h, [0, -(h as i16)]), 3);
            let origin = [10.0 + k as f32 * 11.3, 30.0 + (k % 3) as f32 * 1.7];
            let glyph = GlyphRec::new(origin, slot, Paint::slot(1), row(1));
            if k % 2 == 0 {
                glyph.with_common_flags(flags::SNAP)
            } else {
                glyph
            }
        })
        .collect();
    scene.segments.push(Run::Glyphs(glyphs));
    scene
}

#[test]
fn scrolled_text_moves_by_whole_pixels_and_keeps_its_spacing() {
    // At offsets a quarter, a half and three quarters past whole points,
    // at 1x and 2x, the frame is the unscrolled frame moved by the offset
    // rounded to whole device pixels: no glyph moves on its own, snapped
    // or not, and the quad's edges stay on whole pixels. And it matches
    // the oracle exactly. The glyphs catch a missing rounding on their
    // own: their boxes lie above the quad and the scan runs by rows, so a
    // glyph moved by its own rounding fails first (unrounded, glyph 3 at
    // 1x and [0.25, -0.25] goes up a row at (45, 20)). The last roots are
    // 2x with y a last bit off, as a stretch composed with its inverse
    // lands (1.7 times 1/1.7 is 0.99999994 in f32), and with x and y 0.8e-5
    // off on opposite sides (each within the glyph shader's tolerance of
    // the window's scale; the two 1.6e-5 of 2 apart, past 1e-5 absolute):
    // the glyph shader places glyphs one by one there, so the offset is
    // rounded there too (a quarter point is 0.49999997 pixels under the
    // first: it rounds to 0, not 1).
    let shared = common::shared();
    let squash = 1.7f32 * (1.0 / 1.7);
    assert_ne!(squash, 1.0, "a last bit off");
    let roots = [
        (1.0f32, [1.0f32, 1.0]),
        (2.0, [1.0, 1.0]),
        (2.0, [1.0, squash]),
        (2.0, [1.0 + 0.8e-5, 1.0 - 0.8e-5]),
    ];
    for (scale, [stretch, squash]) in roots {
        let text = |offset: [f32; 2]| {
            let mut scene = scrolled_text(scale, offset, [0.0; 4]);
            scene.rows[0].affine[0][0] *= stretch;
            scene.rows[0].affine[1][1] *= squash;
            scene
        };
        let still = text([0.0, 0.0]).render_on(&shared);
        for part in [0.25f32, 0.5, 0.75] {
            for offset in [[part, -part], [-(1.0 + part), 1.0 + part]] {
                let name = format!("{offset:?} at {scale}x by {stretch}, {squash}");
                let scene = text(offset);
                let frame = scene.render_on(&shared);
                // The offset in device pixels as the root maps it, rounded.
                let [dx, dy] = [scale * stretch * offset[0], scale * squash * offset[1]]
                    .map(|v| v.round() as i64);
                for (x, y, texel) in frame.enumerate_pixels() {
                    let (from_x, from_y) = (i64::from(x) - dx, i64::from(y) - dy);
                    let inside = (0..i64::from(still.width())).contains(&from_x)
                        && (0..i64::from(still.height())).contains(&from_y);
                    let want = if inside {
                        still.get_pixel(from_x as u32, from_y as u32).0
                    } else {
                        [0; 4]
                    };
                    assert_eq!(
                        texel.0, want,
                        "{name}: ({x}, {y}) is not the still frame moved by ({dx}, {dy})"
                    );
                }
                let report = scene.oracle().compare(&frame, OracleTolerance::EXACT);
                println!("{name}: {report}");
                assert!(report.passed, "{name}: {report}");
            }
        }
    }
}

#[test]
fn a_viewport_cuts_scrolled_text_mid_glyph_as_the_oracle_does() {
    // A viewport whose edges fall a fraction into pixels and cross glyphs
    // part way, over text scrolled a quarter, a half and three quarters
    // past whole points, at 1x and 2x: exactly the oracle's frame, and the
    // open frame (no viewport) cut by each pixel's share of the box.
    let shared = common::shared();
    let view = [14.3, 24.35, 70.45, 31.2];
    for scale in [1.0f32, 2.0] {
        for part in [0.25f32, 0.5, 0.75] {
            let offset = [part, -part];
            let name = format!("{offset:?} at {scale}x");
            let cut = scrolled_text(scale, offset, view);
            let frame = cut.render_on(&shared);
            let open = scrolled_text(scale, offset, [0.0; 4]).render_on(&shared);
            let clip_box = common::resolve_rows(&cut.rows)[1].clip_box;
            assert_eq!(
                clip_box,
                view.map(|v| v * scale),
                "{name}: the box does not scroll"
            );
            let report = cut.oracle().compare(&frame, OracleTolerance::EXACT);
            println!("{name}: {report}");
            assert!(report.passed, "{name}: {report}");
            assert_cut(&name, &open, &frame, clip_box, true);
        }
    }
}

#[test]
fn an_idle_frame_draws_nothing_and_takes_no_atlas_lock() {
    let shared = common::shared();
    let scene = scattered(0x1d1e, 2.0, common::root_row(2.0, 0.0, 0.0), 20);
    scene.fill(&shared);
    let mut window = WindowRenderer::new(&shared, scene.config());
    let joined = window.counters().glyphs.lock.taken;
    assert_eq!(joined, 1, "the window joins the atlas");
    let target = RetainedTarget::new(&shared, scene.width, scene.height);
    window.apply(&scene.full());
    window.render(&target);
    let taken = window.counters().glyphs.lock.taken;
    assert_eq!(taken, joined + 1, "the FULL delta's one take");
    for _ in 0..5 {
        window.apply(&FrameDelta::new());
        assert_eq!(window.render(&target).outcome, Outcome::IdenticalComposite);
    }
    assert_eq!(
        window.counters().glyphs.lock.taken,
        taken,
        "idle frames take no lock"
    );
}

#[test]
fn a_raster_written_on_another_thread_draws_on_the_window_thread() {
    // The writer thread puts a fresh raster in the mapped heap (a copy into
    // write-combined memory, the fence, then resident under the lock) while
    // the GPU runs the window's last frame, which reads the block beside
    // it. The window's thread learns a raster is resident only through the
    // atlas lock, as the product does: it assigns the slot once, then
    // applies empty deltas until the slot shows it (the writer's landed
    // flag, then the lock), then draws and reads the picture back.
    // Nothing else orders the writer's bytes before the GPU's read (the
    // pacing counter is relaxed, and runs the other way). Any byte the GPU
    // reads stale shows: the heap is zeroed, and no texel here is 0. The
    // fence's x86-64 leg (the `mfence` that drains write-combining buffers)
    // runs only on an Intel machine.
    const ITERATIONS: u32 = 500;
    const W: u16 = 64;
    const H: u16 = 32;
    let shared = common::device(&DeviceOptions::default());
    assert_eq!(shared.route(), UploadRoute::Mapped, "the mapped heap");
    let tag = tag();
    let pattern = |i: u32, at: usize| 1 + ((i as usize * 7 + at * 13) % 254) as u8;
    let texels = usize::from(W) * usize::from(H);
    let rasters: Vec<Vec<u8>> = (0..ITERATIONS)
        .map(|i| (0..texels).map(|at| pattern(i, at)).collect())
        .collect();
    // Frames the window's thread has submitted: the writer writes raster i
    // once frame i - 1 is submitted, while the GPU runs it.
    let submitted = Arc::new(AtomicU32::new(0));
    let writer = {
        let shared = Arc::clone(&shared);
        let submitted = Arc::clone(&submitted);
        std::thread::spawn(move || {
            for (i, coverage) in (0..ITERATIONS).zip(&rasters) {
                while submitted.load(Ordering::Relaxed) < i {
                    std::thread::yield_now();
                }
                let raster = GlyphRaster {
                    size: [W, H],
                    bearing: [0, 0],
                    format: SlotFormat::Coverage,
                    pixels: coverage,
                };
                shared.fill_glyph(key(tag, i), &raster).expect("room");
            }
        })
    };
    let white = Paint::Literal(Color::rgb(255, 255, 255));
    let mut window = WindowRenderer::new(&shared, common::small_config());
    let target = RetainedTarget::new(&shared, u32::from(W), u32::from(H));
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    let expected: Vec<u8> = (0..=255u8)
        .map(|c| kui_oracle::encode(f32::from(c) / 255.0))
        .collect();
    let mut waited = 0u64;
    for i in 0..ITERATIONS {
        let generation = 1 + (i % 250) as u8;
        let slot = SlotRef::new(i % 64, generation).unwrap();
        let mut segment = delta.begin_segment(header(0));
        segment
            .push_with_bounds_flagged(
                &[GlyphRec::new([0.0, 0.0], slot, white, row(0))],
                [0.0, 0.0, f32::from(W), f32::from(H)],
                1.0,
                kui_records::Run::SLIM,
            )
            .unwrap();
        segment.finish();
        // A slot assigned before its raster is resident lands at the first
        // apply after the writer is done, with no assignment.
        delta.assign_slot(slot, key(tag, i)).unwrap();
        let start = std::time::Instant::now();
        loop {
            window.apply(&delta);
            delta.reset();
            if window.counters().glyphs.pending == 0 {
                break;
            }
            waited += 1;
            assert!(
                start.elapsed().as_secs() < 10,
                "iteration {i}: the raster never became resident"
            );
            std::thread::yield_now();
        }
        window.render_full(&target);
        submitted.store(i + 1, Ordering::Relaxed);
        let pixels = target.read_pixels(&shared);
        for (at, pixel) in pixels.chunks(4).enumerate() {
            let want = expected[usize::from(pattern(i, at))];
            assert!(
                pixel[0].abs_diff(want) <= 1 && pixel[3].abs_diff(pattern(i, at)) <= 1,
                "iteration {i}, texel {at}: drew {pixel:?}, want {want} at alpha {}",
                pattern(i, at)
            );
        }
    }
    writer.join().expect("the writer finishes");
    let glyphs = window.counters().glyphs;
    assert_eq!(
        glyphs.resident + glyphs.landed,
        u64::from(ITERATIONS),
        "each raster shown once, at its assignment or later: {glyphs:?}"
    );
    assert_eq!(glyphs.assigned, u64::from(ITERATIONS), "{glyphs:?}");
    println!(
        "cross-thread: {waited} applies found a raster not yet resident; {} landed late",
        glyphs.landed
    );
}

#[test]
fn a_glyph_runs_stored_bounds_are_what_it_damages() {
    // A glyph record does not carry its raster's box (the slot table does),
    // so a glyph run is damaged by the bounds stored with it. Moving only
    // the bounds, the record unchanged, damages the old and the new box and
    // nothing else; moving the glyph with its bounds clears the old place.
    let shared = common::shared();
    let mut scene = GlyphScene::new(96, 64, 1.0, common::root_row(1.0, 0.0, 0.0));
    let slot = scene.add(Raster::solid(10, 10, [0, -10], 255), 1);
    let glyph = |origin| GlyphRec::new(origin, slot, Paint::slot(1), row(0));
    scene.segments.push(Run::Glyphs(vec![glyph([20.0, 30.0])]));
    scene.fill(&shared);
    let mut window = WindowRenderer::new(&shared, scene.config());
    let mut whole = WindowRenderer::new(&shared, scene.config());
    let targets = [0, 1].map(|_| RetainedTarget::new(&shared, scene.width, scene.height));
    let full = scene.full();
    window.apply(&full);
    whole.apply(&full);
    assert_eq!(window.render(&targets[0]).outcome, Outcome::Full);
    let mut step = |origin: [f32; 2], bounds: [f32; 4]| {
        let mut delta = FrameDelta::new();
        let mut segment = delta.begin_segment(header(0));
        segment
            .push_with_bounds_flagged(&[glyph(origin)], bounds, 1.0, scene.glyph_flags)
            .expect("one row");
        segment.finish();
        window.apply(&delta);
        whole.apply(&delta);
        let outcome = window.render(&targets[0]).outcome;
        let mut rects = window.damage_rects().to_vec();
        rects.sort_unstable();
        whole.render_full(&targets[1]);
        let [a, b] = targets.each_ref().map(|t| t.read_pixels(&shared));
        assert!(b.chunks(4).any(|p| p[3] > 0), "the glyph draws");
        (outcome, rects, differing(&a, &b))
    };
    // The bounds grow from the raster's box, [20, 20, 30, 30], to [20, 20,
    // 70, 40]; no record says where 70 is. Each box is grown by its pad (a
    // pixel) and a 64th and snapped outward; the two overlap: one rect.
    let (outcome, rects, differ) = step([20.0, 30.0], [20.0, 20.0, 70.0, 40.0]);
    assert_eq!(outcome, Outcome::Damaged(1));
    assert_eq!(rects, [[18, 18, 72, 42]], "the new bounds' box");
    assert_eq!(differ, 0);
    // The glyph and its bounds move to [70, 45, 80, 55]: the old bounds'
    // box and the new one, apart.
    let (outcome, rects, differ) = step([70.0, 55.0], [70.0, 45.0, 80.0, 55.0]);
    assert_eq!(outcome, Outcome::Damaged(2));
    assert_eq!(rects, [[18, 18, 72, 42], [68, 43, 82, 57]]);
    assert_eq!(differ, 0, "the old place is cleared");
}

#[test]
fn a_zoomed_glyph_moved_on_a_damaged_frame_leaves_nothing_behind() {
    // Under an 8x zoom a texel spans 8 pixels: a filter that reached half a
    // texel past the raster's box would shade 4 pixels past the run's
    // bounds (the rasters' boxes, padded by a pixel), and a damaged frame
    // would leave them behind when the glyph moves. A turn leaves them past
    // the bounds' box at its corners already at 4x.
    let shared = common::shared();
    for (root, name) in [
        (common::root_row(8.0, 0.0, 0.0), "an 8x zoom"),
        (
            common::turned_row(4.0, 4.0, 20.0, 30.0, -10.0),
            "a 4x zoom turned 20 degrees",
        ),
    ] {
        let mut scene = GlyphScene::new(192, 128, 1.0, root);
        let slot = scene.add(Raster::solid(5, 4, [0, -4], 255), 1);
        let at = |origin| Run::Glyphs(vec![GlyphRec::new(origin, slot, Paint::slot(1), row(0))]);
        scene.segments.push(at([4.0, 8.0]));
        scene.fill(&shared);
        let mut window = WindowRenderer::new(&shared, scene.config());
        let mut whole = WindowRenderer::new(&shared, scene.config());
        let targets = [0, 1].map(|_| RetainedTarget::new(&shared, scene.width, scene.height));
        let full = scene.full();
        window.apply(&full);
        whole.apply(&full);
        assert_eq!(window.render(&targets[0]).outcome, Outcome::Full, "{name}");
        scene.segments[0] = at([12.0, 13.0]);
        let mut delta = FrameDelta::new();
        scene.write_segment(&mut delta, 0);
        window.apply(&delta);
        whole.apply(&delta);
        let report = window.render(&targets[0]);
        assert!(
            matches!(report.outcome, Outcome::Damaged(_)),
            "{name}: {report:?}"
        );
        whole.render_full(&targets[1]);
        let [a, b] = targets.each_ref().map(|t| t.read_pixels(&shared));
        assert!(b.chunks(4).any(|p| p[3] > 0), "{name}: the glyph draws");
        assert_eq!(
            differing(&a, &b),
            0,
            "{name}: the damaged frame draws what the whole one does (rects {:?})",
            window.damage_rects()
        );
    }
}

#[test]
fn an_unsnapped_glyph_sits_on_the_whole_pixel_of_its_subpixel_bin() {
    // A raster key's subpixel bin carries a quarter-pixel shift inside the
    // raster, from the whole pixel kui-types' `subpixel_split` gives (the
    // shader's `glyph_whole`): a fraction of 7/8 or more is the next
    // pixel's bin 0. An unsnapped glyph's raster starts
    // at that whole pixel plus its bearing, texel for pixel, on both axes:
    // its box is whole, so no column or row is lost to the rasterizer's
    // subpixel grid either.
    let fractions = [0.0f32, 0.25, 0.5005, 0.75, 0.8745, 0.8755, 0.99];
    for scale in [1.0, 2.0] {
        let mut scene = GlyphScene::new(128, 40, scale, common::root_row(scale, 0.0, 0.0));
        let mut glyphs = Vec::new();
        for (k, fraction) in fractions.into_iter().enumerate() {
            let slot = scene.add(Raster::solid(4, 5, [0, -5], 255), 1);
            let device = [4.0 + 16.0 * k as f32 + fraction, 20.0 + fraction];
            glyphs.push(GlyphRec::new(
                device.map(|v| v / scale),
                slot,
                Paint::slot(1),
                row(0),
            ));
        }
        scene.segments.push(Run::Glyphs(glyphs));
        let image = scene.render_on(&common::shared());
        for (k, fraction) in fractions.into_iter().enumerate() {
            let whole = i64::from(fraction >= 0.875);
            let x0 = 4 + 16 * k as i64 + whole;
            let y0 = 20 + whole - 5;
            let lit: Vec<(i64, i64)> = (y0 - 2..y0 + 8)
                .flat_map(|y| (x0 - 2..x0 + 7).map(move |x| (x, y)))
                .filter(|&(x, y)| image.get_pixel(x as u32, y as u32).0[3] > 0)
                .collect();
            let want: Vec<(i64, i64)> = (y0..y0 + 5)
                .flat_map(|y| (x0..x0 + 4).map(move |x| (x, y)))
                .collect();
            assert_eq!(lit, want, "{scale}x at a fraction of {fraction}");
        }
        let report = scene.oracle().compare(&image, OracleTolerance::EXACT);
        assert!(report.passed, "{scale}x: {report}");
    }
}

#[test]
fn an_unsnapped_glyph_at_a_tie_sits_where_its_key_was_binned() {
    // At a quarter's middle the key's bin rounds away from zero, so a
    // negative coordinate mirrors a positive one: -0.125 is bin 3 of pixel
    // -1 (floor(x + 1/8) takes it to pixel 0), and -16.875 carries to
    // -17, bin 0. Both axes, at 1x and 2x; a large bearing brings the
    // negative origins on screen.
    const BEARING: [i16; 2] = [64, 60];
    // Device origins and the whole pixel each axis's key was binned from.
    let cases: [([f32; 2], [i64; 2]); 6] = [
        ([30.125, -0.125], [30, -1]),
        ([46.875, -16.875], [47, -17]),
        ([-0.125, 20.125], [-1, 20]),
        ([-16.875, 36.875], [-17, 37]),
        ([-32.124, -32.124], [-32, -32]),
        ([-47.125, -47.125], [-48, -48]),
    ];
    for scale in [1.0, 2.0] {
        let mut scene = GlyphScene::new(128, 112, scale, common::root_row(scale, 0.0, 0.0));
        let mut glyphs = Vec::new();
        for (device, _) in cases {
            let slot = scene.add(Raster::solid(4, 5, BEARING, 255), 1);
            glyphs.push(GlyphRec::new(
                device.map(|v| v / scale),
                slot,
                Paint::slot(1),
                row(0),
            ));
        }
        scene.segments.push(Run::Glyphs(glyphs));
        let image = scene.render_on(&common::shared());
        let mut want: Vec<(i64, i64)> = cases
            .iter()
            .flat_map(|&(_, [wx, wy])| {
                let [x0, y0] = [wx + i64::from(BEARING[0]), wy + i64::from(BEARING[1])];
                (y0..y0 + 5).flat_map(move |y| (x0..x0 + 4).map(move |x| (x, y)))
            })
            .collect();
        want.sort_unstable();
        let mut lit: Vec<(i64, i64)> = image
            .enumerate_pixels()
            .filter(|(_, _, p)| p.0[3] > 0)
            .map(|(x, y, _)| (i64::from(x), i64::from(y)))
            .collect();
        lit.sort_unstable();
        assert_eq!(lit, want, "{scale}x");
        let report = scene.oracle().compare(&image, OracleTolerance::EXACT);
        assert!(report.passed, "{scale}x: {report}");
    }
}

#[test]
fn an_unsnapped_glyph_at_a_nan_origin_draws_nothing() {
    // A NaN coordinate has no whole pixel: the glyph draws nothing. WGSL
    // leaves a NaN's conversion to i32 unspecified, and a backend that
    // gives 0 would put the glyph at its bearing, top left; Metal's does
    // not, so this guards other backends and the oracle (whose
    // `whole_pixel` test covers it directly). The glyph at (30, 30) draws.
    for scale in [1.0, 2.0] {
        let mut scene = GlyphScene::new(48, 40, scale, common::root_row(scale, 0.0, 0.0));
        let mut glyphs = Vec::new();
        for device in [
            [30.0, 30.0],
            [f32::NAN, 10.0],
            [10.0, f32::NAN],
            [f32::NAN; 2],
        ] {
            let slot = scene.add(Raster::solid(4, 5, [2, 2], 255), 1);
            glyphs.push(GlyphRec::new(
                device.map(|v| v / scale),
                slot,
                Paint::slot(1),
                row(0),
            ));
        }
        scene.segments.push(Run::Glyphs(glyphs));
        let image = scene.render_on(&common::shared());
        let lit: Vec<(u32, u32)> = image
            .enumerate_pixels()
            .filter(|(_, _, p)| p.0[3] > 0)
            .map(|(x, y, _)| (x, y))
            .collect();
        let want: Vec<(u32, u32)> = (32..37)
            .flat_map(|y| (32..36).map(move |x| (x, y)))
            .collect();
        assert_eq!(lit, want, "{scale}x");
        let report = scene.oracle().compare(&image, OracleTolerance::EXACT);
        assert!(report.passed, "{scale}x: {report}");
    }
}

#[test]
fn a_near_singular_glyph_draws_nothing() {
    // A row that squashes x to 1e-19 of a pixel: the glyph has no area, and
    // its inverse is past the shader's bound. Unbounded, its strip still
    // reached the pixel centres on its edge (x = 2.5), where the box test
    // passes at q.x = 0 and half the column's coverage was drawn.
    let squashed =
        RowLocal::new(None, RowKind::Affine).with_affine([[1.0e-19, 0.0], [0.0, 1.0], [2.5, 2.0]]);
    let mut scene = GlyphScene::new(16, 16, 1.0, squashed);
    let slot = scene.add(Raster::solid(4, 4, [0, 0], 255), 1);
    scene.segments.push(Run::Glyphs(vec![GlyphRec::new(
        [0.0, 0.0],
        slot,
        Paint::slot(1),
        row(0),
    )]));
    let lit = |image: &image::RgbaImage| image.pixels().filter(|p| p.0 != [0; 4]).count();
    assert_eq!(lit(scene.oracle().image()), 0, "the oracle");
    assert_eq!(lit(&scene.render_on(&common::shared())), 0, "the renderer");
}

#[test]
fn a_full_delta_after_a_content_loss_rewrites_every_slot() {
    let shared = common::shared();
    let scene = scattered(0x1055, 1.0, common::root_row(1.0, 0.0, 0.0), 20);
    scene.fill(&shared);
    let mut window = WindowRenderer::new(&shared, scene.config());
    let target = RetainedTarget::new(&shared, scene.width, scene.height);
    let full = scene.full();
    window.apply(&full);
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    let before = target.read_pixels(&shared);
    assert!(before.chunks(4).any(|p| p[3] > 0), "the scene draws");
    window.simulate_content_loss();
    let report = window.apply(&full);
    assert_eq!(
        report.slot_bytes,
        u64::from(GLYPH_SLOTS) * 16,
        "the loss took the slot table: every entry is written again"
    );
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    assert_eq!(differing(&before, &target.read_pixels(&shared)), 0);
}

#[test]
fn a_slots_reset_draws_no_glyph_and_redraws_whole() {
    let shared = common::shared();
    let mut scene = GlyphScene::new(64, 32, 1.0, common::root_row(1.0, 0.0, 0.0));
    let mut glyphs = Vec::new();
    for k in 0..3u8 {
        let slot = scene.add(Raster::solid(6, 8, [0, -8], 255), 1 + k);
        glyphs.push(GlyphRec::new(
            [4.0 + 10.0 * f32::from(k), 12.0],
            slot,
            Paint::slot(1),
            row(0),
        ));
    }
    scene.segments.push(Run::Glyphs(glyphs));
    scene.segments.push(Run::Quads(vec![QuadRec::new(
        [40.0, 20.0, 60.0, 30.0],
        Paint::slot(2),
        row(0),
    )]));
    scene.fill(&shared);
    let mut window = WindowRenderer::new(&shared, scene.config());
    let target = RetainedTarget::new(&shared, scene.width, scene.height);
    window.apply(&scene.full());
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    let glyph_drawn =
        |image: &image::RgbaImage| (4..30).any(|x| (4..12).any(|y| image.get_pixel(x, y).0[3] > 0));
    assert!(
        glyph_drawn(&read_image(&shared, &target)),
        "the glyphs draw"
    );
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::SLOTS_RESET);
    let report = window.apply(&delta);
    assert_eq!(report.slot_bytes, 3 * 16, "the three shown slots emptied");
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    let image = read_image(&shared, &target);
    assert!(!glyph_drawn(&image), "no glyph draws after the reset");
    assert!(image.get_pixel(50, 25).0[3] > 0, "the quad still draws");
    let glyphs = window.counters().glyphs;
    assert_eq!((glyphs.resets, glyphs.pending), (2, 0), "{glyphs:?}");
}

#[test]
fn a_scale_change_redraws_whole_at_the_new_scale() {
    let shared = common::shared();
    let scene = scattered(0x5ca1e, 2.0, common::root_row(2.0, 0.0, 0.0), 30);
    scene.fill(&shared);
    let mut window = WindowRenderer::new(
        &shared,
        WindowConfig {
            scale: 1.0,
            ..scene.config()
        },
    );
    let target = RetainedTarget::new(&shared, scene.width, scene.height);
    window.apply(&scene.full());
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    // At scale 1 the rows' 2x is a zoom: the transformed path. (Read back
    // in the oracle's byte order, as `render_on` reads.)
    let zoomed = to_rgba(target.read_pixels(&shared));
    window.set_scale(2.0);
    assert_eq!(
        window.render(&target).outcome,
        Outcome::Full,
        "a scale change redraws whole"
    );
    let now = to_rgba(target.read_pixels(&shared));
    let fresh = scene.render_on(&shared);
    assert_eq!(differing(&now, fresh.as_raw()), 0, "as a window made at 2x");
    assert_ne!(differing(&now, &zoomed), 0, "the two paths differ here");
    window.set_scale(f32::NAN);
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    assert_eq!(
        differing(&to_rgba(target.read_pixels(&shared)), &zoomed),
        0,
        "a scale that is not finite and positive is 1"
    );
}

#[test]
fn a_lost_device_places_no_raster_on_either_route() {
    for route in [UploadRoute::Mapped, UploadRoute::QueueWrite] {
        // Its own device: destroying the shared one would end the other
        // tests.
        let shared = common::device(&DeviceOptions {
            upload: Some(route),
            ..DeviceOptions::default()
        });
        assert_eq!(shared.route(), route);
        let tag = tag();
        let raster = Raster::solid(4, 4, [0, -4], 255);
        assert_eq!(shared.fill_glyph(key(tag, 0), &raster.raster()), Ok(()));
        shared.device().destroy();
        let _ = shared.poll(wgpu::PollType::wait_indefinitely());
        assert!(shared.is_lost(), "destroying the device reports its loss");
        let empty = Raster::solid(0, 12, [0, 0], 0);
        for asked in ["first", "again"] {
            assert_eq!(
                shared.fill_glyph(key(tag, 1), &raster.raster()),
                Err(GlyphUnplaced::Lost),
                "{route:?}, asked {asked}"
            );
            assert_eq!(
                shared.fill_glyph(key(tag, 2), &empty.raster()),
                Err(GlyphUnplaced::Lost),
                "{route:?}, an empty raster, asked {asked}"
            );
        }
        let stats = shared.glyph_atlas_stats();
        assert_eq!(
            (stats.resident, stats.rasters, stats.lost, stats.heap_used),
            (1, 1, 2, 16),
            "{route:?}: no block taken: {stats:?}"
        );
    }
}

#[test]
fn eviction_never_overwrites_in_flight_glyph_and_reclaims_after_retirement() {
    common::busy_group();
    // A 2048 B glyph heap fits one 40x40 (1600 B) raster at a time. Frame n
    // keeps the GPU busy before drawing raster A (coverage 255). While frame n
    // is still in flight, frame n+1 drops A's slot reference (unpinning A) and
    // tries to place raster B (coverage 64, 1600 B): live device-wide
    // submission fencing must refuse eviction (transient AtlasFull) so unified
    // memory is not overwritten under frame n. Once frame n completes, B must
    // recover automatically from transient AtlasFull, evict A, and draw exact.
    let shared = common::device(&DeviceOptions {
        glyph_heap_bytes: 2048,
        ..DeviceOptions::default()
    });
    let busy = common::busy_pipeline(&shared, 20_000);
    let mut scene = GlyphScene::new(1024, 1024, 1.0, common::root_row(1.0, 0.0, 0.0));
    let slot = scene.add(Raster::solid(40, 40, [0, -40], 255), 1);
    scene.rasters.push(Raster::solid(40, 40, [0, -40], 64));
    let glyph = |slot| {
        Run::Glyphs(vec![GlyphRec::new(
            [30.0, 90.0],
            slot,
            Paint::slot(1),
            row(0),
        )])
    };
    scene.segments.push(glyph(slot));
    assert_eq!(
        shared.fill_glyph(scene.key(0), &scene.rasters[0].raster()),
        Ok(())
    );
    let (width, height) = (scene.width, scene.height);
    let drawn = |pixels: Vec<u8>| {
        image::RgbaImage::from_raw(width, height, to_rgba(pixels)).expect("pixels")
    };
    let oracle_a = scene.oracle();
    let mut window = WindowRenderer::new(&shared, scene.config());
    let target = RetainedTarget::new(&shared, scene.width, scene.height);
    window.apply(&scene.full());
    window.render_full(&target);
    let report = oracle_a.compare(&drawn(target.read_pixels(&shared)), OracleTolerance::EXACT);
    assert!(report.passed, "warm-up drew raster A: {report}");
    assert!(window.begin_frame(), "GPU idle before frame n");

    // Frame n spins on the GPU before reading raster A from offset 0.
    window.render_full_after(&target, |encoder| {
        common::busy_pass(encoder, &busy, &target)
    });
    let frame_n = target.copy_out(&shared);

    // Unpin A while frame n is still in flight on the GPU.
    let mut reset = FrameDelta::new();
    reset.flags.insert(DeltaFlags::SLOTS_RESET);
    let applied = window.apply(&reset);
    assert!(
        !applied.in_place,
        "frame n must still be running on the GPU while A is unpinned"
    );

    // Attempting to place B must NOT evict/overwrite in-flight raster A.
    assert_eq!(
        shared.fill_glyph(scene.key(1), &scene.rasters[1].raster()),
        Err(GlyphUnplaced::AtlasFull),
        "in-flight glyph A must not be overwritten before frame n completes"
    );
    assert_eq!(shared.glyph_atlas_stats().evicted, 0);

    // Wait for frame n via readback and confirm raster A rendered uncorrupted.
    let report = oracle_a.compare(&drawn(frame_n.read(&shared)), OracleTolerance::EXACT);
    assert!(report.passed, "frame n drew uncorrupted raster A: {report}");

    // Now that frame n retired, B must automatically recover from transient
    // AtlasFull, evict A, and render pixel-exact in frame n+2.
    assert_eq!(
        shared.fill_glyph(scene.key(1), &scene.rasters[1].raster()),
        Ok(()),
        "transient AtlasFull must recover once frame n retires"
    );
    assert_eq!(shared.glyph_atlas_stats().evicted, 1);

    let next_slot = slot.reused();
    scene.segments[0] = glyph(next_slot);
    scene.slots[0] = (next_slot.generation(), 1);
    let mut delta = FrameDelta::new();
    delta
        .assign_slot(next_slot, scene.key(1))
        .expect("a glyph slot");
    scene.write_segment(&mut delta, 0);
    window.apply(&delta);
    window.render_full(&target);
    let report = scene
        .oracle()
        .compare(&drawn(target.read_pixels(&shared)), OracleTolerance::EXACT);
    assert!(report.passed, "frame n+2 drew raster B: {report}");
}

/// C-dim (design 1.3 flow 15) through the slotted pass: glyph runs in the
/// overlay band, every other raster a colour one (so both glyph
/// pipelines' dimmed twins draw), then a quad after them (so drawn by its
/// beside-slotted dimmed pipeline), all under a modal; the modal's quad; a
/// glyph above it. Under the modal every pixel is the undimmed composite's at
/// `1 - dim` of its linear colour; the modal and the glyph above it are
/// as they were.
#[test]
fn a_modal_dim_covers_glyphs_and_a_quad_beside_them_under_it() {
    let shared = common::shared();
    let mut scene = scattered(0xd1_6a5e, 1.0, common::root_row(1.0, 0.0, 0.0), 40);
    scene.colourize(0xc0_d1a5, 2);
    scene.overlay_from = 0;
    let beside = [4u32, 4, 52, 34];
    scene.segments.push(Run::Quads(vec![QuadRec::new(
        beside.map(|edge| edge as f32),
        Paint::Literal(Color::rgba(200, 60, 40, 180)),
        row(0),
    )]));
    let modal = [60u32, 40, 120, 100];
    scene.segments.push(Run::Quads(vec![
        QuadRec::new(
            modal.map(|edge| edge as f32),
            Paint::Literal(Color::rgb(235, 235, 220)),
            row(0),
        )
        .with_common_flags(flags::SNAP),
    ]));
    let modal_segment = SegmentId::new(scene.segments.len() as u32 - 1, 0).expect("small");
    let mark = scene.add(Raster::solid(10, 12, [0, -12], 255), 3);
    scene.segments.push(Run::Glyphs(vec![GlyphRec::new(
        [80.0, 70.0],
        mark,
        Paint::slot(2),
        row(0),
    )]));
    let (plain, _) = scene.draw_on(&shared, |_| {});
    let (dimmed, _) = scene.draw_on(&shared, |window| {
        let mut dim = FrameDelta::new();
        dim.set_base_dim(0.4, Some(modal_segment));
        window.apply(&dim);
    });
    let width = scene.width;
    let [x0, y0, x1, y1] = modal;
    let in_modal = |x: u32, y: u32| (x0..x1).contains(&x) && (y0..y1).contains(&y);
    let in_beside =
        |x: u32, y: u32| (beside[0]..beside[2]).contains(&x) && (beside[1]..beside[3]).contains(&y);
    let pixel = |image: &image::RgbaImage, x, y| image.get_pixel(x, y).0;
    // Glyph ink alone: the quad beside them would meet the count by itself.
    let inked = (0..scene.height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .filter(|&(x, y)| !in_modal(x, y) && !in_beside(x, y) && pixel(&plain, x, y)[3] > 0)
        .count();
    println!("glyph ink under the modal: {inked} pixels");
    assert!(inked > 500, "glyph ink under the modal: {inked} pixels");
    let (under, at) = common::worst_over(
        dimmed.as_raw(),
        |x, y| common::dimmed_px(pixel(&plain, x, y), 0.6),
        width,
        |x, y| !in_modal(x, y),
    );
    println!("glyphs under a 0.4 dim: worst {under} levels off at {at:?}");
    assert!(under <= 2, "under the modal: {under} levels off at {at:?}");
    let (over, at) =
        common::worst_over(dimmed.as_raw(), |x, y| pixel(&plain, x, y), width, in_modal);
    // The glyph above (10 x 12 at 80, 58) lies inside the modal.
    assert_eq!(over, 0, "the modal and the glyph above it, off at {at:?}");
}
