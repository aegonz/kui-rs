//! Layering driven by what changed: frames of row moves and in-place
//! reshapes, layered from the changes alone, leave the layers that a window
//! layering every frame from scratch computes, and draw its pixels, on a
//! mixed scene with and without effects (effects reshaped in place and
//! reparented rows among them; an effect reshaped in place, then its row
//! moved) and on a board
//! of the key rows' shape (a group per key); and a move or a reshape walks
//! no more of a scene ten times larger, nor visits more of its groups.
//! Needs the Metal adapter; never skipped.

mod common;

use common::{Rng, differing};
use kui_records::{
    DeltaFlags, EffectRec, FrameDelta, Layer, LineRec, Paint, PaletteEntry, PropId, QuadRec,
    Record, RowIndex, RowKind, RowLocal, SegmentHeader, SegmentId,
};
use kui_render::{EncodeMode, FrameReport, RetainedTarget, WindowConfig, WindowRenderer};
use kui_types::Color;
use std::sync::Arc;

const WIDTH: u32 = 160;
const HEIGHT: u32 = 120;
const SEGMENTS: usize = 240;
const FRAMES: u32 = 1500;
const CHECK_EVERY: u32 = 25;

fn row(index: u32) -> Option<RowIndex> {
    RowIndex::new(index).ok()
}

fn config() -> WindowConfig {
    WindowConfig {
        max_quads: 1 << 15,
        max_lines: 1 << 15,
        max_rows: 16,
        max_segments: 1 << 13,
        max_runs: 1 << 15,
        ..WindowConfig::default()
    }
}

/// A stretch of one segment's records of one kind, on one row. An effect
/// is a barrier: in no group, it starts a new epoch of the layering.
#[derive(Clone)]
enum Stretch {
    Quads(Vec<QuadRec>),
    Lines(Vec<LineRec>),
    Effect(EffectRec),
}

/// Row 0 the root; 1 a scroll with a viewport; 2 a panel transform; 3 a
/// transform inside the scroll; 4 and 5 opacity rows (no container of
/// their own) under 2 and 1, each with a translation; 6 a transform under
/// the root and 7 one under 3, each a thin hair.
fn rows() -> Vec<RowLocal> {
    let mut scroll = RowLocal::new(row(0), RowKind::Scroll).with_translation(0.0, -4.0);
    scroll.params = [8.0, 8.0, 150.0, 110.0];
    let mut faded = RowLocal::new(row(2), RowKind::Opacity).with_translation(3.0, 1.0);
    faded.opacity = 0.75;
    let mut inner = RowLocal::new(row(1), RowKind::Opacity).with_translation(-2.0, 5.0);
    inner.opacity = 0.5;
    vec![
        common::root_row(1.0, 0.0, 0.0),
        scroll,
        RowLocal::new(row(0), RowKind::Affine).with_translation(20.0, 10.0),
        RowLocal::new(row(1), RowKind::Affine).with_translation(4.0, 2.0),
        faded,
        inner,
        RowLocal::new(row(0), RowKind::Affine).with_translation(0.0, 40.0),
        RowLocal::new(row(3), RowKind::Affine).with_translation(60.0, 0.0),
    ]
}

/// A translucent colour: draw order shows in the pixels.
fn color(rng: &mut Rng) -> Color {
    let channel = |rng: &mut Rng| rng.below(256) as u8;
    Color::rgba(
        channel(rng),
        channel(rng),
        channel(rng),
        96 + rng.below(160) as u8,
    )
}

fn rect(rng: &mut Rng) -> [f32; 4] {
    let (x, y) = (rng.unit() * 150.0, rng.unit() * 110.0);
    let (w, h) = (2.0 + rng.unit() * 40.0, 2.0 + rng.unit() * 30.0);
    [x, y, x + w, y + h]
}

fn quad(rng: &mut Rng, on: u32) -> QuadRec {
    QuadRec::new(
        rect(rng),
        Paint::Literal(color(rng)),
        RowIndex::new(on).expect("small"),
    )
}

/// An effect over a random rect on row `on`.
fn effect(rng: &mut Rng, on: u32) -> EffectRec {
    EffectRec::new(rect(rng), 0, 0, RowIndex::new(on).expect("small"))
}

/// Row `local` again under `parent` as a `kind` row, with its own affine,
/// opacity, clip and parameters.
fn reparented(local: RowLocal, parent: u32, kind: RowKind) -> RowLocal {
    let mut moved = RowLocal::new(row(parent), kind).with_affine(local.affine);
    moved.opacity = local.opacity;
    moved.clip = local.clip;
    moved.params = local.params;
    moved
}

fn line(rng: &mut Rng, on: u32) -> LineRec {
    let [x0, y0, x1, y1] = rect(rng);
    LineRec::new(
        [x0, y0],
        [x1, y1],
        1.0 + rng.unit() * 3.0,
        Paint::Literal(color(rng)),
        RowIndex::new(on).expect("small"),
    )
}

/// The app side: every segment's stretches, keys and liveness, the rows.
struct Scene {
    /// Whether one stretch in twelve is an effect; without, the scene's
    /// groups run long (no barrier starts a new epoch).
    effects: bool,
    /// The reparent edits made of rows 5, 6 and 7.
    reparented: [u32; 3],
    segments: Vec<Vec<Stretch>>,
    keys: Vec<u64>,
    generations: Vec<u32>,
    live: Vec<bool>,
    rows: Vec<RowLocal>,
}

impl Scene {
    fn new(rng: &mut Rng, effects: bool) -> Self {
        let mut scene = Self {
            effects,
            segments: vec![Vec::new(); SEGMENTS],
            keys: vec![0; SEGMENTS],
            generations: vec![0; SEGMENTS],
            live: vec![false; SEGMENTS],
            rows: rows(),
            reparented: [0; 3],
        };
        for index in 0..SEGMENTS {
            scene.refill(rng, index);
        }
        scene
    }

    /// New content on random rows: a structural change. With `effects`,
    /// one stretch in twelve is an effect, on the scroll (row 1) or a
    /// transform inside it (3 and 7); without, it is quads.
    fn refill(&mut self, rng: &mut Rng, index: usize) {
        let stretches = 1 + rng.below(3) as usize;
        self.segments[index] = (0..stretches)
            .map(|_| {
                let on = rng.below(self.rows.len() as u64) as u32;
                let count = 1 + rng.below(3) as usize;
                match rng.below(12) {
                    0 if self.effects => {
                        let on = [1, 3, 7][rng.below(3) as usize];
                        Stretch::Effect(effect(rng, on))
                    }
                    1..=4 => Stretch::Lines((0..count).map(|_| line(rng, on)).collect()),
                    _ => Stretch::Quads((0..count).map(|_| quad(rng, on)).collect()),
                }
            })
            .collect();
        self.keys[index] = rng.below(1000);
        self.live[index] = true;
    }

    /// New boxes for the same kinds, counts and rows: the runs change shape
    /// in place, an effect's rect with them (a barrier reshaped in place).
    fn reshape(&mut self, rng: &mut Rng, index: usize) {
        for stretch in &mut self.segments[index] {
            match stretch {
                Stretch::Quads(quads) => {
                    for q in quads.iter_mut() {
                        *q = quad(rng, q.row());
                    }
                }
                Stretch::Lines(lines) => {
                    for l in lines.iter_mut() {
                        *l = line(rng, l.row());
                    }
                }
                Stretch::Effect(e) => *e = effect(rng, e.row()),
            }
        }
    }

    /// A row's translation moved, by whole and fractional steps, and one
    /// time in four its scale changed: a container's pixel then changes,
    /// and with it the pads, in its units, of every run under it.
    fn move_row(&mut self, rng: &mut Rng, index: usize) {
        let step =
            |rng: &mut Rng| (rng.below(13) as f32 - 6.0) * [1.0, 0.5, 0.37][rng.below(3) as usize];
        let row = &mut self.rows[index];
        row.affine[2][0] = (row.affine[2][0] + step(rng)).clamp(-40.0, 120.0);
        row.affine[2][1] = (row.affine[2][1] + step(rng)).clamp(-40.0, 100.0);
        if rng.below(4) == 0 {
            let scale = [0.5, 1.0, 1.25, 2.0][rng.below(4) as usize];
            row.affine[0][0] = scale;
            row.affine[1][1] = scale;
        }
    }

    fn header(&self, index: usize) -> SegmentHeader {
        SegmentHeader {
            id: SegmentId::new(index as u32, self.generations[index]).expect("small"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: self.keys[index],
            clip_group: 0,
        }
    }

    fn write(&self, delta: &mut FrameDelta, index: usize) {
        let mut segment = delta.begin_segment(self.header(index));
        for stretch in &self.segments[index] {
            match stretch {
                Stretch::Quads(quads) => segment.push(quads),
                Stretch::Lines(lines) => segment.push(lines),
                Stretch::Effect(e) => segment.push(std::slice::from_ref(e)),
            }
        }
        segment.finish();
    }

    fn write_row(&self, delta: &mut FrameDelta, index: usize) {
        delta.write_row(
            PropId::new(index as u32, 0).expect("small"),
            self.rows[index],
        );
    }

    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for index in (0..SEGMENTS).filter(|&i| self.live[i]) {
            self.write(&mut delta, index);
        }
        for index in 0..self.rows.len() {
            self.write_row(&mut delta, index);
        }
        delta
            .write_palette(0, &[PaletteEntry::from_color(Color::rgb(9, 9, 9))])
            .expect("fits");
        delta
    }

    /// One frame of random edits, mostly moves and in-place reshapes.
    fn edit(&mut self, rng: &mut Rng, delta: &mut FrameDelta) {
        delta.reset();
        let roll = rng.below(100);
        let mut moves = usize::from(roll < 40);
        let mut reshapes = usize::from((40..70).contains(&roll));
        if roll >= 85 {
            moves = 1 + rng.below(2) as usize;
            reshapes = 2 + rng.below(5) as usize;
        }
        for _ in 0..moves {
            let index = 1 + rng.below(self.rows.len() as u64 - 1) as usize;
            self.move_row(rng, index);
            self.write_row(delta, index);
        }
        for _ in 0..reshapes {
            let index = rng.below(SEGMENTS as u64) as usize;
            if self.live[index] {
                self.reshape(rng, index);
                self.write(delta, index);
            }
        }
        match roll {
            70..75 => {
                // A new opacity for a row with no container of its own.
                let index = 4 + rng.below(2) as usize;
                self.rows[index].opacity = [1.0, 0.75, 0.5][rng.below(3) as usize];
                self.write_row(delta, index);
            }
            75..80 => {
                let index = rng.below(SEGMENTS as u64) as usize;
                if self.live[index] {
                    // Same shape, new colours.
                    for stretch in &mut self.segments[index] {
                        if let Stretch::Quads(quads) = stretch {
                            for q in quads.iter_mut() {
                                *q = q.with_fill(Paint::Literal(color(rng)));
                            }
                        }
                    }
                    self.write(delta, index);
                }
            }
            85..88 => {
                // Reparenting, a regroup (structural): row 5 between the
                // scroll and the transform inside it, row 7 between that
                // transform and the scroll, or row 6 between a transform
                // and an opacity row (its runs then join the root's
                // container, or leave it for their own).
                let index = [5, 6, 7][rng.below(3) as usize];
                let local = self.rows[index];
                let parent = local.parent().map_or(0, RowIndex::get);
                let kind = local.row_kind().expect("a kind");
                let (parent, kind) = match index {
                    5 | 7 => (if parent == 1 { 3 } else { 1 }, kind),
                    _ if kind == RowKind::Affine => (parent, RowKind::Opacity),
                    _ => (parent, RowKind::Affine),
                };
                self.rows[index] = reparented(local, parent, kind);
                self.reparented[index - 5] += 1;
                self.write_row(delta, index);
            }
            80..85 => {
                // Structural: new content, a removal or a key change.
                let index = rng.below(SEGMENTS as u64) as usize;
                match rng.below(3) {
                    0 => {
                        self.refill(rng, index);
                        self.write(delta, index);
                    }
                    1 if self.live[index] => {
                        delta.remove_segment(self.header(index).id);
                        self.live[index] = false;
                        self.generations[index] += 1;
                    }
                    _ if self.live[index] => {
                        self.keys[index] = rng.below(1000);
                        self.write(delta, index);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// What a run of [`stepwise_scene`] counted.
struct SceneCounts {
    /// Frames that layered, those that walked under a quarter of a fresh
    /// build's entries, and those that walked and layered under a quarter
    /// of its work.
    layered: u32,
    light: u32,
    worked: u32,
    /// Frames whose painter list was sorted again while it held effects:
    /// a subset of the frames that can move a barrier among the runs (a
    /// write in place that changes a run count or turns a run into an
    /// effect can too, with no sort).
    sorted: u32,
    /// Frames whose effect count changed (an effect came or went).
    changed: u32,
    /// The most effects any frame held.
    most_effects: u32,
    reparented: [u32; 3],
}

impl SceneCounts {
    /// The changes alone drive one in `share` of the frames that layer at
    /// least (the positive control that the stepwise path runs), and rows
    /// 5, 6 and 7 were each reparented.
    fn assert_stepwise(&self, share: u32) {
        let Self {
            layered,
            light,
            worked,
            ..
        } = *self;
        assert!(light * share > layered, "{light} of {layered}");
        assert!(worked * share > layered, "{worked} of {layered}");
        assert!(
            self.reparented.iter().all(|&edits| edits > 0),
            "rows 5, 6 and 7 reparented {:?} times",
            self.reparented
        );
    }
}

/// A window layering from the changes, and a window layering everything
/// again every frame, fed the same frames of the random scene from `seed`
/// (an eighth of them two deltas before one render): the same layers every
/// frame, and the same pixels every [`CHECK_EVERY`] frames, with rows
/// reparented among the edits, and with `effects`, effects (barriers)
/// reshaped in place.
fn stepwise_scene(seed: u64, effects: bool) -> SceneCounts {
    let shared = common::shared();
    let mut rng = Rng(seed);
    let mut scene = Scene::new(&mut rng, effects);
    let mut stepwise = WindowRenderer::new(&shared, config());
    let mut scratch = WindowRenderer::new(&shared, config());
    let (target_a, target_b) = (
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
    );
    let full = scene.full();
    stepwise.apply(&full);
    scratch.apply(&full);
    let first = stepwise.render_full(&target_a);
    scratch.render_full(&target_b);
    let mut delta = FrameDelta::new();
    let mut counts = SceneCounts {
        layered: 0,
        light: 0,
        worked: 0,
        sorted: 0,
        changed: 0,
        most_effects: first.effect_barriers,
        reparented: [0; 3],
    };
    let mut effects = first.effect_barriers;
    for frame in 1..=FRAMES {
        if rng.below(8) == 0 {
            // Two deltas before one render.
            scene.edit(&mut rng, &mut delta);
            stepwise.apply(&delta);
            scratch.apply(&delta);
        }
        scene.edit(&mut rng, &mut delta);
        stepwise.apply(&delta);
        scratch.apply(&delta);
        // Layered again from nothing: the mode switch drops the layering.
        scratch.set_encode_mode(EncodeMode::PerRun);
        scratch.set_encode_mode(EncodeMode::Layered);
        let sorts = stepwise.counters().store.sorts;
        let report = stepwise.render_full(&target_a);
        let whole = scratch.render_full(&target_b);
        assert_eq!(
            stepwise.layers(),
            scratch.layers(),
            "frame {frame}: the layers differ"
        );
        if report.footprint_writes + report.layer_writes > 0 {
            counts.layered += 1;
            counts.light += u32::from(report.entries_walked < whole.entries_walked / 4);
            // The walk and the offsets computed (a marked pass's work,
            // which the walk leaves out).
            counts.worked += u32::from(
                report.entries_walked + report.layer_writes
                    < (whole.entries_walked + whole.layer_writes) / 4,
            );
        }
        let sorted = stepwise.counters().store.sorts > sorts;
        counts.sorted += u32::from(sorted && report.effect_barriers > 0);
        counts.changed += u32::from(report.effect_barriers != effects);
        counts.most_effects = counts.most_effects.max(report.effect_barriers);
        effects = report.effect_barriers;
        if frame % CHECK_EVERY == 0 {
            let (a, b) = (target_a.read_pixels(&shared), target_b.read_pixels(&shared));
            assert!(a.chunks(4).any(|p| p != [0; 4]), "the scene draws");
            assert_eq!(differing(&a, &b), 0, "frame {frame}: the pixels differ");
        }
    }
    counts.reparented = scene.reparented;
    eprintln!(
        "effects {effects}: {} of {} layering frames walked under a quarter of the entries, \
         {} walked and layered under a quarter of a fresh build's; {} frames sorted the \
         list with effects in it, {} changed their effect count (at most {})",
        counts.light,
        counts.layered,
        counts.worked,
        counts.sorted,
        counts.changed,
        counts.most_effects,
        effects = scene.effects,
    );
    counts
}

/// [`stepwise_scene`] with effects; the changes alone drive a third of the
/// frames that layer (920 and 915 of 1,264 with this seed). The frames
/// that can move a barrier in the painter list must be many: 40 frames
/// that sorted the list while it held effects (94 with this seed) and 10
/// frames whose effects came or went (13). A red here may be F-789 (a run
/// keeping an offset a child group that left gave it) as well as F-782 (a
/// barrier keeping a run's layer after a sort): the failing frame's edit
/// tells them apart.
#[test]
fn stepwise_layers_equal_layers_from_scratch() {
    let counts = stepwise_scene(0x2545_f491_4f6c_dd1d, true);
    counts.assert_stepwise(3);
    assert!(
        counts.sorted >= 40 && counts.changed >= 10,
        "{} frames sorted with effects, {} changed their count",
        counts.sorted,
        counts.changed
    );
}

/// [`stepwise_scene`] without effects: the scene's groups run long (no
/// barrier starts a new epoch), the shape of an app that records none. A
/// change in a long group walks more of it, so the changes alone drive one
/// in five of the frames that layer at least (310 and 311 of 1,294 with
/// this seed, a margin of about a quarter): a red here after a change to
/// what a walk costs asks for a new count, not a fix, when the layers
/// still equal a fresh build's.
#[test]
fn stepwise_layers_equal_layers_from_scratch_without_effects() {
    let counts = stepwise_scene(0x9e37_79b9_7f4a_7c15, false);
    counts.assert_stepwise(5);
    assert_eq!(counts.most_effects, 0, "anchor: no effect drawn");
}

/// Apply `delta` to both windows, layer `scratch` again from nothing, and
/// render both: the stepwise and the fresh reports, once the two windows'
/// layers and pixels are asserted equal.
fn step_both(
    shared: &kui_render::DeviceShared,
    [stepwise, scratch]: [&mut WindowRenderer; 2],
    [target_a, target_b]: [&RetainedTarget; 2],
    delta: &FrameDelta,
    what: &str,
) -> [FrameReport; 2] {
    stepwise.apply(delta);
    scratch.apply(delta);
    scratch.set_encode_mode(EncodeMode::PerRun);
    scratch.set_encode_mode(EncodeMode::Layered);
    let report = stepwise.render_full(target_a);
    let whole = scratch.render_full(target_b);
    assert_eq!(
        stepwise.layers(),
        scratch.layers(),
        "{what}: the layers differ"
    );
    let (a, b) = (target_a.read_pixels(shared), target_b.read_pixels(shared));
    assert_eq!(differing(&a, &b), 0, "{what}: the pixels differ");
    [report, whole]
}

/// An effect reshaped in place beside a run reshaped in place, then its
/// container moved (F-764 B's release check, F1). Row 1, a transform under
/// the root, holds a quad, an effect (a barrier, in no group) and a quad
/// over the first; 32 quads on row 2 pad the window. The frame that
/// re-records the effect over a new rect and, in the same delta, reshapes
/// the first quad stays incremental (it layers, walking under a quarter of
/// the entries a fresh build walks, and visits fewer than every group
/// once) and leaves a fresh build's layers and pixels. The next frame,
/// which moves row 1, leaves them too, walking fewer entries than a fresh
/// build.
#[test]
fn an_effect_reshaped_in_place_then_its_row_moved_layers_as_from_scratch() {
    let shared = common::shared();
    let mut rng = Rng(0x5851_f42d_4c95_7f2d);
    let on = |index: u32| RowIndex::new(index).expect("small");
    let fill = |shade: u8| Paint::Literal(Color::rgba(shade, 90, 255 - shade, 180));
    let first = |w: f32| QuadRec::new([0.0, 0.0, w, 20.0], fill(40), on(1));
    let barrier = |x: f32| EffectRec::new([x, 4.0, x + 30.0, 24.0], 0, 0, on(1));
    let over = QuadRec::new([12.0, 6.0, 50.0, 30.0], fill(200), on(1));
    let header = |index: u32| SegmentHeader {
        id: SegmentId::new(index, 0).expect("small"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: u64::from(index),
        clip_group: 0,
    };
    let row_one = |x: f32| RowLocal::new(row(0), RowKind::Affine).with_translation(x, 8.0);
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    for (index, local) in [
        common::root_row(1.0, 0.0, 0.0),
        row_one(10.0),
        RowLocal::new(row(0), RowKind::Affine).with_translation(4.0, 60.0),
    ]
    .into_iter()
    .enumerate()
    {
        delta.write_row(PropId::new(index as u32, 0).expect("small"), local);
    }
    let mut segment = delta.begin_segment(header(0));
    segment.push(&[first(40.0)]);
    segment.finish();
    let mut segment = delta.begin_segment(header(1));
    segment.push(&[barrier(8.0)]);
    segment.finish();
    let mut segment = delta.begin_segment(header(2));
    segment.push(&[over]);
    segment.finish();
    for index in 3..35 {
        let mut segment = delta.begin_segment(header(index));
        segment.push(&[quad(&mut rng, 2)]);
        segment.finish();
    }
    delta
        .write_palette(0, &[PaletteEntry::from_color(Color::rgb(9, 9, 9))])
        .expect("fits");
    let mut stepwise = WindowRenderer::new(&shared, config());
    let mut scratch = WindowRenderer::new(&shared, config());
    let targets = [
        &RetainedTarget::new(&shared, WIDTH, HEIGHT),
        &RetainedTarget::new(&shared, WIDTH, HEIGHT),
    ];
    step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &delta,
        "the full frame",
    );
    delta.reset();
    let mut segment = delta.begin_segment(header(1));
    segment.push(&[barrier(20.0)]);
    segment.finish();
    let mut segment = delta.begin_segment(header(0));
    segment.push(&[first(56.0)]);
    segment.finish();
    let [report, whole] = step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &delta,
        "the effect and the quad reshaped",
    );
    assert!(report.effect_barriers > 0, "{:?}", work(&report));
    assert!(
        report.footprint_writes + report.layer_writes > 0
            && report.entries_walked * 4 < whole.entries_walked
            // A fresh build visits every group twice.
            && report.groups_visited * 2 < whole.groups_visited,
        "not incremental: {:?} against {:?}",
        work(&report),
        work(&whole)
    );
    delta.reset();
    delta.write_row(PropId::new(1, 0).expect("small"), row_one(17.5));
    let [report, whole] = step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &delta,
        "row 1 moved",
    );
    assert!(
        report.entries_walked < whole.entries_walked,
        "not incremental: {:?} against {:?}",
        work(&report),
        work(&whole)
    );
}

/// The list of [`list_window`]: `rows` rows in a scroll's content, each a
/// background quad, two lines and a border quad (three runs), and two
/// hairs, each its own transform row, under the root (`flat` false) or
/// inside the scroll's content (`flat` true).
struct List {
    rows: u32,
    flat: bool,
    hair: f32,
    wide: Vec<bool>,
}

impl List {
    fn hair_rows(&self) -> [RowLocal; 2] {
        let parent = if self.flat { row(1) } else { row(0) };
        [
            RowLocal::new(parent, RowKind::Affine).with_translation(0.0, 30.0 + self.hair),
            RowLocal::new(parent, RowKind::Affine).with_translation(40.0 + self.hair, 0.0),
        ]
    }

    fn write_rows(&self, delta: &mut FrameDelta) {
        let mut scroll = RowLocal::new(row(0), RowKind::Scroll);
        scroll.params = [0.0, 0.0, f32::from(WIDTH as u16), f32::from(HEIGHT as u16)];
        delta.write_row(
            PropId::new(0, 0).expect("row 0"),
            common::root_row(1.0, 0.0, 0.0),
        );
        delta.write_row(PropId::new(1, 0).expect("row 1"), scroll);
        for (at, hair) in self.hair_rows().into_iter().enumerate() {
            delta.write_row(PropId::new(2 + at as u32, 0).expect("small"), hair);
        }
    }

    fn header(index: u32) -> SegmentHeader {
        SegmentHeader {
            id: SegmentId::new(index, 0).expect("small"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: u64::from(index),
            clip_group: 0,
        }
    }

    fn write_row(&self, delta: &mut FrameDelta, index: u32) {
        let content = RowIndex::new(1).expect("row 1");
        let y = index as f32 * 8.0;
        let right = if self.wide[index as usize] {
            150.0
        } else {
            130.0
        };
        let fill = |shade: u8| Paint::Literal(Color::rgba(shade, 90, 160, 200));
        let mut segment = delta.begin_segment(Self::header(index));
        segment.push(&[QuadRec::new([2.0, y, right, y + 6.0], fill(40), content)]);
        segment.push(&[
            LineRec::new([4.0, y + 1.0], [20.0, y + 5.0], 1.0, fill(200), content),
            LineRec::new(
                [24.0, y + 5.0],
                [right - 4.0, y + 5.0],
                1.0,
                fill(120),
                content,
            ),
        ]);
        segment
            .push(&[QuadRec::new([2.0, y, right, y + 6.0], fill(10), content)
                .with_border(fill(250), 1.0)]);
        segment.finish();
    }

    fn write_hairs(&self, delta: &mut FrameDelta) {
        let fill = Paint::Literal(Color::rgba(250, 250, 40, 220));
        for (at, (a, b)) in [([0.0, 0.0], [150.0, 0.0]), ([0.0, 0.0], [0.0, 110.0])]
            .into_iter()
            .enumerate()
        {
            let on = RowIndex::new(2 + at as u32).expect("small");
            let mut segment = delta.begin_segment(Self::header(self.rows + at as u32));
            segment.push(&[LineRec::new(a, b, 1.0, fill, on)]);
            segment.finish();
        }
    }

    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for index in 0..self.rows {
            self.write_row(&mut delta, index);
        }
        self.write_hairs(&mut delta);
        self.write_rows(&mut delta);
        delta
            .write_palette(0, &[PaletteEntry::from_color(Color::rgb(9, 9, 9))])
            .expect("fits");
        delta
    }
}

/// The reports of 16 frames that each move the hairs by 1.5 px, then of
/// 16 that each re-record one row 20 px wider or back, on a list of `rows`
/// rows.
fn list_reports(rows: u32, flat: bool) -> (Vec<FrameReport>, Vec<FrameReport>) {
    let shared = common::shared();
    let config = WindowConfig {
        max_segments: (rows + 2).next_power_of_two().max(1024),
        max_runs: (4 * rows).next_power_of_two().max(4096),
        max_quads: (4 * rows).next_power_of_two().max(8192),
        max_lines: (4 * rows).next_power_of_two().max(8192),
        ..config()
    };
    let mut list = List {
        rows,
        flat,
        hair: 0.0,
        wide: vec![false; rows as usize],
    };
    let mut window = WindowRenderer::new(&shared, config);
    let target = RetainedTarget::new(&shared, WIDTH, HEIGHT);
    window.apply(&list.full());
    window.render_full(&target);
    let mut delta = FrameDelta::new();
    let mut moves = Vec::new();
    for _ in 0..16 {
        delta.reset();
        list.hair += 1.5;
        list.write_rows(&mut delta);
        window.apply(&delta);
        moves.push(window.render_full(&target));
    }
    let mut reshapes = Vec::new();
    for frame in 0..16 {
        delta.reset();
        let index = (frame * 7) % 12;
        list.wide[index as usize] = !list.wide[index as usize];
        list.write_row(&mut delta, index);
        window.apply(&delta);
        reshapes.push(window.render_full(&target));
    }
    (moves, reshapes)
}

/// The work of a frame that layered: footprints, offsets, entries walked
/// and group visits.
type Work = (u32, u32, u32, u32);

/// A frame's [`Work`].
fn work(report: &FrameReport) -> Work {
    (
        report.footprint_writes,
        report.layer_writes,
        report.entries_walked,
        report.groups_visited,
    )
}

/// Moving the hairs (under the root, or inside the list's own group) and
/// re-recording one row wider each do the same layering work, and walk no
/// more entries, at 200 rows and at 2,000: what they cost follows what
/// changed, not the list. The reshape does layer (the positive control).
#[test]
fn a_move_or_a_reshape_costs_the_same_in_a_list_ten_times_longer() {
    for flat in [false, true] {
        let (small_moves, small_reshapes) = list_reports(200, flat);
        let (large_moves, large_reshapes) = list_reports(2000, flat);
        for (small, large) in [
            (&small_moves, &large_moves),
            (&small_reshapes, &large_reshapes),
        ] {
            let small: Vec<_> = small.iter().map(work).collect();
            let large: Vec<_> = large.iter().map(work).collect();
            assert_eq!(small, large, "flat {flat}");
            assert!(
                large.iter().all(|&(_, _, walked, _)| walked <= 16),
                "flat {flat}: {large:?}"
            );
        }
        assert!(
            large_reshapes
                .iter()
                .all(|r| r.footprint_writes >= 3 && r.layer_writes >= 3),
            "flat {flat}: each reshape layers its row's three runs"
        );
    }
}

/// A run re-recorded in place starts with an empty cache; its offset,
/// computed again unchanged, must still be written back, because a later
/// structural frame that layers only the entries it touched reads every
/// other run's offset from its cache. Here row 5 is re-recorded wider (its
/// offsets 0, 1 and 2 stay), then the last row is removed: the layers
/// still equal a window that layers everything from scratch.
#[test]
fn a_reshaped_run_keeps_its_cached_offset_for_a_later_structural_frame() {
    let shared = common::shared();
    let rows = 200;
    let window = || {
        let config = WindowConfig {
            max_segments: 1024,
            max_runs: 4096,
            max_quads: 8192,
            max_lines: 8192,
            ..config()
        };
        WindowRenderer::new(&shared, config)
    };
    let mut list = List {
        rows,
        flat: false,
        hair: 0.0,
        wide: vec![false; rows as usize],
    };
    let (mut stepwise, mut scratch) = (window(), window());
    let target = RetainedTarget::new(&shared, WIDTH, HEIGHT);
    let full = list.full();
    stepwise.apply(&full);
    scratch.apply(&full);
    stepwise.render_full(&target);
    scratch.render_full(&target);
    let mut delta = FrameDelta::new();
    let mut frame = |delta: &FrameDelta, stepwise: &mut WindowRenderer| {
        stepwise.apply(delta);
        scratch.apply(delta);
        scratch.set_encode_mode(EncodeMode::PerRun);
        scratch.set_encode_mode(EncodeMode::Layered);
        let report = stepwise.render_full(&target);
        scratch.render_full(&target);
        assert_eq!(stepwise.layers(), scratch.layers(), "the layers differ");
        report
    };
    list.wide[5] = true;
    list.write_row(&mut delta, 5);
    let reshape = frame(&delta, &mut stepwise);
    assert!(
        reshape.layer_writes >= 3 && reshape.entries_walked <= 16,
        "the reshape is layered stepwise: {reshape:?}"
    );
    delta.reset();
    delta.remove_segment(List::header(rows - 1).id);
    let removal = frame(&delta, &mut stepwise);
    assert!(
        removal.layer_writes < 3 * rows / 4,
        "the removal layers only what it touched: {removal:?}"
    );
}

/// More segments reshaped in one frame than the store lists (64 ranges at
/// these capacities), with few enough vacated footprints that those alone
/// would not layer everything (210 of about 900 entries), overflow its
/// list, and the frame layers every entry: the layers and pixels still
/// equal a window layering from scratch. A store that dropped the
/// reshapes past its list would leave those runs' footprints empty, and
/// their lines and borders a layer too low.
#[test]
fn reshapes_past_the_stores_list_layer_every_entry() {
    let shared = common::shared();
    let rows = 300;
    let window = || {
        let config = WindowConfig {
            max_segments: 1024,
            max_runs: 1024,
            max_quads: 8192,
            max_lines: 8192,
            ..config()
        };
        WindowRenderer::new(&shared, config)
    };
    let mut list = List {
        rows,
        flat: false,
        hair: 0.0,
        wide: vec![false; rows as usize],
    };
    let (mut stepwise, mut scratch) = (window(), window());
    let (target_a, target_b) = (
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
    );
    let full = list.full();
    stepwise.apply(&full);
    scratch.apply(&full);
    stepwise.render_full(&target_a);
    scratch.render_full(&target_b);
    let mut delta = FrameDelta::new();
    for index in 0..70 {
        list.wide[index as usize] = true;
        list.write_row(&mut delta, index);
    }
    stepwise.apply(&delta);
    scratch.apply(&delta);
    scratch.set_encode_mode(EncodeMode::PerRun);
    scratch.set_encode_mode(EncodeMode::Layered);
    let report = stepwise.render_full(&target_a);
    scratch.render_full(&target_b);
    assert!(report.footprint_writes >= 210, "{report:?}");
    assert_eq!(stepwise.layers(), scratch.layers(), "the layers differ");
    let (a, b) = (target_a.read_pixels(&shared), target_b.read_pixels(&shared));
    assert_eq!(differing(&a, &b), 0, "the pixels differ");
}

/// A board of the key rows' shape (F-764): every key is a segment with an
/// Affine row of its own (its origin) in a scroll's content and an Affine
/// chassis row inside that, so every key is a group in the content's
/// group, with its chassis a group inside it. A key paints a plate on the
/// content row itself, a face on its own row, a label on its chassis and,
/// for some, a rim on its own row after the label. Hairs on a row under the
/// root sit between keys in painter's order (after keys 40, 55, 70 and 85),
/// so the content's container holds several groups. Without `plates` a
/// key paints its plate on its own row, so the content's group holds the
/// keys' groups one after another, as a widget board's keys draw only in
/// their own rows (F-770's stretches of groups). A key's row may be an
/// opacity row instead (`flat`: its runs then sit in the content's group
/// and its chassis is a group there), and its rim may go on its chassis
/// row (`low`: the same runs, one on another row).
struct Board {
    keys: usize,
    /// Per key: its origin, its chassis offset, its face's size, whether it
    /// has a rim, its order key, its generation and whether it is live.
    at: Vec<[f32; 2]>,
    chassis: Vec<[f32; 2]>,
    face: Vec<[f32; 2]>,
    rim: Vec<bool>,
    order: Vec<u64>,
    generations: Vec<u32>,
    live: Vec<bool>,
    flat: Vec<bool>,
    low: Vec<bool>,
    /// Per key: its label on its own row, not its chassis (a key up: its
    /// chassis then holds a run only with its rim low; pressing it puts the
    /// label on the chassis, whose group appears in the key's, F-771 4a).
    up: Vec<bool>,
    /// Per key: 24 small quads on its own row after its label (a key of
    /// many entries).
    fat: Vec<bool>,
    /// Per key: its label on the next key's row (a group its segment opens
    /// that the next key's runs join).
    tail: Vec<bool>,
    /// Per key: an effect in place of its line (1) or after its records
    /// (2), a barrier either way; 0 for none.
    fx: Vec<u8>,
    /// Whether the keys paint their plates on the content row.
    plates: bool,
    /// The content's scroll, its viewport's right edge, and the hairs'
    /// row's offset across.
    scroll: f32,
    view: f32,
    hairs: f32,
}

/// The hairs' segments come after the keys'.
const HAIRS: usize = 4;

impl Board {
    /// `keys` keys (at least 100) at `at`, a third with a rim.
    fn with(keys: usize, at: impl Iterator<Item = [f32; 2]>) -> Self {
        assert!(keys >= 100, "the hairs sit among the first 100 keys");
        Self {
            keys,
            at: at.take(keys).collect(),
            chassis: vec![[2.0, 2.0]; keys],
            face: vec![[14.0, 10.0]; keys],
            rim: (0..keys).map(|index| index % 3 == 0).collect(),
            order: (0..keys).map(|index| 2 * index as u64 + 1).collect(),
            generations: vec![0; keys],
            live: vec![true; keys],
            flat: vec![false; keys],
            low: vec![false; keys],
            up: vec![false; keys],
            fat: vec![false; keys],
            tail: vec![false; keys],
            fx: vec![0; keys],
            plates: true,
            scroll: 0.0,
            view: 156.0,
            hairs: 0.0,
        }
    }

    /// Keys at random places, most overlapping others.
    fn scattered(keys: usize, rng: &mut Rng) -> Self {
        let at: Vec<_> = (0..keys)
            .map(|_| [rng.unit() * 140.0, rng.unit() * 100.0 + 4.0])
            .collect();
        Self::with(keys, at.into_iter())
    }

    /// Keys on a grid ten across, each 20 by 16 units apart: a key's
    /// neighbours are the same on every board of 100 keys or more.
    fn grid(keys: usize) -> Self {
        Self::with(
            keys,
            (0..keys).map(|index| {
                [
                    (index % 10) as f32 * 20.0 + 2.0,
                    (index / 10) as f32 * 16.0 + 4.0,
                ]
            }),
        )
    }

    fn config(&self) -> WindowConfig {
        let rows = (3 + 2 * self.keys as u32).next_power_of_two();
        WindowConfig {
            max_rows: rows,
            max_segments: (self.keys as u32 + 8).next_power_of_two().max(1024),
            max_runs: (8 * self.keys as u32).next_power_of_two().max(4096),
            max_quads: (8 * self.keys as u32).next_power_of_two().max(8192),
            max_lines: (8 * self.keys as u32).next_power_of_two().max(8192),
            ..config()
        }
    }

    const fn key_row(index: usize) -> u32 {
        3 + 2 * index as u32
    }

    fn header(&self, index: usize) -> SegmentHeader {
        let order_key = if index < self.keys {
            self.order[index]
        } else {
            // After key 40, 55, 70 or 85.
            2 * (40 + 15 * (index - self.keys) as u64) + 2
        };
        let generation = self.generations.get(index).copied().unwrap_or(0);
        SegmentHeader {
            id: SegmentId::new(index as u32, generation).expect("small"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key,
            clip_group: 0,
        }
    }

    fn write_key(&self, delta: &mut FrameDelta, index: usize) {
        let on = |row: u32| RowIndex::new(row).expect("small");
        let (content, key, chassis) = (
            on(1),
            on(Self::key_row(index)),
            on(Self::key_row(index) + 1),
        );
        let [x, y] = self.at[index];
        let [w, h] = self.face[index];
        let fill = |shade: u8| Paint::Literal(Color::rgba(shade, 120, 255 - shade, 170));
        let mut segment = delta.begin_segment(self.header(index));
        let plate = if self.plates {
            ([x - 1.0, y + 1.0, x + w + 1.0, y + h + 2.0], content)
        } else {
            ([-1.0, 1.0, w + 1.0, h + 2.0], key)
        };
        segment.push(&[QuadRec::new(plate.0, fill(30), plate.1)]);
        segment.push(&[QuadRec::new([0.0, 0.0, w, h], fill(90), key)]);
        if self.fx[index] == 1 {
            segment.push(&[EffectRec::new([1.0, 1.0, w - 1.0, h - 1.0], 0, 0, chassis)]);
        } else {
            segment.push(&[LineRec::new(
                [1.0, h / 2.0],
                [w - 4.0, h / 2.0],
                1.5,
                fill(220),
                if self.tail[index] {
                    on(Self::key_row(index + 1))
                } else if self.up[index] {
                    key
                } else {
                    chassis
                },
            )]);
        }
        if self.fat[index] {
            for at in 0..24 {
                let (x, y) = ((at % 6) as f32 * 4.0, (at / 6) as f32 * 4.0);
                segment.push(&[QuadRec::new(
                    [x, y, x + 4.5, y + 4.5],
                    fill(40 + 8 * at as u8),
                    key,
                )]);
            }
        }
        if self.rim[index] {
            let on = if self.low[index] { chassis } else { key };
            segment
                .push(&[QuadRec::new([0.0, 0.0, w, h], fill(160), on).with_border(fill(250), 1.0)]);
        }
        if self.fx[index] == 2 {
            segment.push(&[EffectRec::new([0.0, 0.0, w, h], 0, 0, key)]);
        }
        segment.finish();
    }

    fn write_hair(&self, delta: &mut FrameDelta, at: usize) {
        let fill = Paint::Literal(Color::rgba(250, 250, 40, 200));
        let y = 10.0 + at as f32 * 25.0;
        let mut segment = delta.begin_segment(self.header(self.keys + at));
        segment.push(&[LineRec::new(
            [0.0, y],
            [150.0, y + 3.0],
            1.0,
            fill,
            RowIndex::new(2).expect("small"),
        )]);
        segment.finish();
    }

    fn write_row(delta: &mut FrameDelta, index: u32, row: RowLocal) {
        delta.write_row(PropId::new(index, 0).expect("small"), row);
    }

    fn write_scroll(&self, delta: &mut FrameDelta) {
        let mut scroll = RowLocal::new(row(0), RowKind::Scroll).with_translation(0.0, self.scroll);
        scroll.params = [4.0, 4.0, self.view, 116.0];
        Self::write_row(delta, 1, scroll);
    }

    fn write_hairs_row(&self, delta: &mut FrameDelta) {
        Self::write_row(
            delta,
            2,
            RowLocal::new(row(0), RowKind::Affine).with_translation(self.hairs, 1.0),
        );
    }

    fn write_key_rows(&self, delta: &mut FrameDelta, index: usize) {
        let [x, y] = self.at[index];
        let [cx, cy] = self.chassis[index];
        let kind = if self.flat[index] {
            RowKind::Opacity
        } else {
            RowKind::Affine
        };
        Self::write_row(
            delta,
            Self::key_row(index),
            RowLocal::new(row(1), kind).with_translation(x, y),
        );
        Self::write_row(
            delta,
            Self::key_row(index) + 1,
            RowLocal::new(row(Self::key_row(index)), RowKind::Affine).with_translation(cx, cy),
        );
    }

    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        Self::write_row(&mut delta, 0, common::root_row(1.0, 0.0, 0.0));
        self.write_scroll(&mut delta);
        self.write_hairs_row(&mut delta);
        for index in 0..self.keys {
            self.write_key_rows(&mut delta, index);
            if self.live[index] {
                self.write_key(&mut delta, index);
            }
        }
        for at in 0..HAIRS {
            self.write_hair(&mut delta, at);
        }
        delta
            .write_palette(0, &[PaletteEntry::from_color(Color::rgb(9, 9, 9))])
            .expect("fits");
        delta
    }

    /// A step of `-6..=6` units, a whole, half or fractional one.
    fn step(rng: &mut Rng) -> f32 {
        (rng.below(13) as f32 - 6.0) * [1.0, 0.5, 0.37][rng.below(3) as usize]
    }

    /// One frame of random edits: mostly a key or a chassis moved, a key
    /// reshaped in place, the content scrolled or its viewport resized,
    /// the hairs' row moved (the last two change the entry of a container
    /// with several groups); now and then a structural change (a rim added
    /// or dropped, a key removed or back at a new generation of its
    /// segment index, a new order key, a reset, a key's row made an
    /// opacity row or a transform again, a rim moved onto the chassis row or
    /// back).
    fn edit(&mut self, rng: &mut Rng, delta: &mut FrameDelta) {
        delta.reset();
        let index = rng.below(self.keys as u64) as usize;
        match rng.below(100) {
            0..28 => {
                self.at[index][0] = (self.at[index][0] + Self::step(rng)).clamp(-10.0, 150.0);
                self.at[index][1] = (self.at[index][1] + Self::step(rng)).clamp(-10.0, 110.0);
                self.write_key_rows(delta, index);
            }
            28..42 => {
                self.chassis[index][0] =
                    (self.chassis[index][0] + Self::step(rng)).clamp(-6.0, 12.0);
                self.chassis[index][1] =
                    (self.chassis[index][1] + Self::step(rng)).clamp(-6.0, 12.0);
                self.write_key_rows(delta, index);
            }
            42..64 if self.live[index] => {
                // The same runs, new boxes: in place.
                self.face[index] = [8.0 + rng.unit() * 14.0, 6.0 + rng.unit() * 10.0];
                self.write_key(delta, index);
            }
            64..68 => {
                self.scroll = (self.scroll + Self::step(rng)).clamp(-20.0, 20.0);
                self.write_scroll(delta);
            }
            68..71 => {
                self.view = (self.view + Self::step(rng)).clamp(100.0, 160.0);
                self.write_scroll(delta);
            }
            71..75 => {
                // Over the content, or right of it: the hairs' groups
                // then stop overlapping the content's in the root group.
                self.hairs = if self.hairs > 80.0 {
                    rng.unit() * 20.0
                } else {
                    160.0 + rng.unit() * 20.0
                };
                self.write_hairs_row(delta);
            }
            75..80 => {
                // Two keys moved in one frame.
                let other = rng.below(self.keys as u64) as usize;
                for index in [index, other] {
                    self.at[index][1] = (self.at[index][1] + Self::step(rng)).clamp(-10.0, 110.0);
                    self.write_key_rows(delta, index);
                }
            }
            80..84 if self.live[index] => {
                self.rim[index] = !self.rim[index];
                self.write_key(delta, index);
            }
            84..86 => {
                if self.live[index] {
                    delta.remove_segment(self.header(index).id);
                    self.live[index] = false;
                    self.generations[index] += 1;
                } else {
                    self.live[index] = true;
                    self.write_key(delta, index);
                }
            }
            86..88 if self.live[index] => {
                self.order[index] = rng.below(2 * self.keys as u64 + 2);
                self.write_key(delta, index);
            }
            88 => *delta = self.full(),
            89..92 => {
                // Its runs into the content's group or out of it, through
                // the rows alone.
                self.flat[index] = !self.flat[index];
                self.write_key_rows(delta, index);
            }
            92..95 if self.live[index] && self.rim[index] => {
                // Its rim onto the chassis row or back: a run on another row.
                self.low[index] = !self.low[index];
                self.write_key(delta, index);
            }
            _ => {}
        }
    }
}

/// A scattered board, most keys overlapping others and each drawing only
/// in its own rows, layered whole every frame draws, pixel for pixel, what
/// the per-run reference draws (each run in painter's order): on the full
/// frame and after each of 60 edits. Layered whole, the content's group
/// takes the full pass, whose stretches of keys in a row share one query
/// (F-770); the reference shares no code with the layering, so a stretch
/// that dropped a candidate or an earlier key of its own draws a key under
/// one it overlaps and is seen here. A third window layers from the
/// changes, its marked passes querying each key's own footprint, and must
/// keep the same layers: a stretch that kept a candidate its key does not
/// overlap raises the key's offset, which no pixel shows.
#[test]
fn a_key_board_layered_whole_draws_as_the_per_run_reference() {
    let shared = common::shared();
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut board = Board::scattered(300, &mut rng);
    board.plates = false;
    let mut layered = WindowRenderer::new(&shared, board.config());
    let mut stepwise = WindowRenderer::new(&shared, board.config());
    let mut reference = WindowRenderer::new(&shared, board.config());
    reference.set_encode_mode(EncodeMode::PerRun);
    let (target_a, target_b, target_c) = (
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
    );
    let mut delta = board.full();
    let mut marked = 0;
    for frame in 0..=60 {
        if frame > 0 {
            board.edit(&mut rng, &mut delta);
        }
        layered.apply(&delta);
        stepwise.apply(&delta);
        reference.apply(&delta);
        // A switch of mode drops the layering: the frame layers whole.
        layered.set_encode_mode(EncodeMode::PerRun);
        layered.set_encode_mode(EncodeMode::Layered);
        let report = layered.render_full(&target_a);
        let direct = reference.render_full(&target_b);
        let changes = stepwise.render_full(&target_c);
        marked += u32::from(changes.layer_writes > 0 && changes.layer_fallbacks == 0);
        if frame == 0 {
            // The positive control that stretches of keys formed: 415
            // queries for 300 keys when written, 681 with every key a
            // stretch of its own; the bound, 11 in 6 keys, sits between,
            // clear of both.
            assert!(
                report.layer_queries > 0 && (report.layer_queries as usize) * 6 < board.keys * 11,
                "{} queries for {} keys",
                report.layer_queries,
                board.keys
            );
        }
        assert!(
            report.layer_fallbacks > 0 && report.layer_writes > 0,
            "frame {frame}: layered whole: {report:?}"
        );
        assert_eq!(
            stepwise.layers(),
            layered.layers(),
            "frame {frame}: the layers from the changes differ"
        );
        assert!(
            report.ordered_instances > 0 && direct.ordered_instances == 0,
            "frame {frame}: the lists and the reference ran"
        );
        let (a, b) = (target_a.read_pixels(&shared), target_b.read_pixels(&shared));
        assert!(a.chunks(4).any(|p| p != [0; 4]), "the board draws");
        let differ = differing(&a, &b);
        assert_eq!(
            differ, 0,
            "frame {frame}: the layered lists and the per-run reference differ in {differ} pixels"
        );
    }
    // The positive control: the third window's marked passes ran.
    assert!(marked >= 20, "{marked} frames layered from the changes");
}

/// On a board of the key rows' shape, a window layering from the changes,
/// one layering everything again every frame, and one layering from the
/// changes and drawing only what changed (`render`), fed the same frames
/// (an eighth of them two deltas before one render): the same layers every
/// frame and the same pixels every [`CHECK_EVERY`] frames (the third
/// window's damaged draws read the carried groups' trees). The changes
/// alone must drive half the frames that layer at least, each visiting
/// under a tenth of the groups (the positive control that the work lists,
/// not a walk over every group, drive them; 358 of 509 when written), and
/// nine in ten cuts that the layering takes stepwise carry child groups'
/// entries (F-764 A1's positive control).
#[test]
fn stepwise_layers_of_a_key_board_equal_layers_from_scratch() {
    let shared = common::shared();
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut board = Board::scattered(300, &mut rng);
    let mut stepwise = WindowRenderer::new(&shared, board.config());
    let mut scratch = WindowRenderer::new(&shared, board.config());
    let mut damaged = WindowRenderer::new(&shared, board.config());
    let (target_a, target_b, target_c) = (
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
    );
    let full = board.full();
    for window in [&mut stepwise, &mut scratch, &mut damaged] {
        window.apply(&full);
    }
    stepwise.render_full(&target_a);
    scratch.render_full(&target_b);
    damaged.render(&target_c);
    let mut delta = FrameDelta::new();
    let (mut light, mut layered) = (0u32, 0u32);
    let (mut carrying, mut cuts, mut whole_cuts) = (0u32, 0u32, 0u32);
    let mut keeping = 0u32;
    for frame in 1..=600 {
        if rng.below(8) == 0 {
            board.edit(&mut rng, &mut delta);
            for window in [&mut stepwise, &mut scratch, &mut damaged] {
                window.apply(&delta);
            }
        }
        board.edit(&mut rng, &mut delta);
        for window in [&mut stepwise, &mut scratch, &mut damaged] {
            window.apply(&delta);
        }
        scratch.set_encode_mode(EncodeMode::PerRun);
        scratch.set_encode_mode(EncodeMode::Layered);
        let report = stepwise.render_full(&target_a);
        let whole = scratch.render_full(&target_b);
        damaged.render(&target_c);
        assert_eq!(
            stepwise.layers(),
            scratch.layers(),
            "frame {frame}: the layers differ"
        );
        assert_eq!(
            damaged.layers(),
            scratch.layers(),
            "frame {frame}: the damaged window's layers differ"
        );
        if report.footprint_writes + report.layer_writes > 0 {
            layered += 1;
            light += u32::from(report.groups_visited * 10 < whole.groups_visited);
        }
        // A cut visits every group for the layers, as a fresh build does,
        // but those it keeps whole (F-764 A2), and its visits for the
        // absolute layers are apart (F-771 step 3); one with a fallback (a
        // reset carries nothing by design) is counted apart. A cut carries
        // nearly every child group: the content's and the scroll's alone
        // would not reach a share of the keys'.
        let groups = whole.groups_visited - scratch.groups_rebased();
        if report.groups_visited - stepwise.groups_rebased() + report.groups_kept == groups {
            if report.layer_fallbacks == 0 {
                cuts += 1;
                carrying += u32::from(report.entries_carried * 10 >= groups * 8);
                // And keeps nearly every group whole (F-764 A2): a key's
                // edit leaves the other keys' groups as they were.
                keeping += u32::from(report.groups_kept * 10 >= groups * 8);
            } else {
                whole_cuts += 1;
            }
        }
        if frame % CHECK_EVERY == 0 {
            let (a, b, c) = (
                target_a.read_pixels(&shared),
                target_b.read_pixels(&shared),
                target_c.read_pixels(&shared),
            );
            assert!(a.chunks(4).any(|p| p != [0; 4]), "the board draws");
            assert_eq!(differing(&a, &b), 0, "frame {frame}: the pixels differ");
            assert_eq!(
                differing(&c, &b),
                0,
                "frame {frame}: the damaged window's pixels differ"
            );
        }
    }
    eprintln!("{light} of {layered} layering frames visited under a tenth of the groups");
    eprintln!(
        "{carrying} of {cuts} stepwise cuts carried 8 in 10 groups' entries, {keeping} kept 8 \
         in 10 groups whole; {whole_cuts} cuts with a fallback"
    );
    assert!(light * 2 > layered, "{light} of {layered}");
    assert!(
        cuts >= 30 && carrying * 10 >= cuts * 9,
        "{carrying} of {cuts}"
    );
    assert!(keeping * 10 >= cuts * 9, "{keeping} of {cuts}");
}

/// A smaller board with one to four edits a frame, so a cut meets a row's
/// or a container's change in the same update far more often than in
/// [`stepwise_layers_of_a_key_board_equal_layers_from_scratch`] (one frame
/// in eight there): what a kept group's tests read (F-764 A2's council,
/// Fable).
#[test]
fn stepwise_layers_of_a_densely_edited_key_board_equal_layers_from_scratch() {
    let shared = common::shared();
    let mut rng = Rng(0x51ed_270b);
    let mut board = Board::scattered(150, &mut rng);
    let mut stepwise = WindowRenderer::new(&shared, board.config());
    let mut scratch = WindowRenderer::new(&shared, board.config());
    let mut damaged = WindowRenderer::new(&shared, board.config());
    let (target_a, target_b, target_c) = (
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
    );
    let full = board.full();
    for window in [&mut stepwise, &mut scratch, &mut damaged] {
        window.apply(&full);
    }
    stepwise.render_full(&target_a);
    scratch.render_full(&target_b);
    damaged.render(&target_c);
    let mut delta = FrameDelta::new();
    let (mut keeping, mut seeded) = (0u32, 0u32);
    for frame in 1..=400 {
        for _ in 0..=rng.below(4) {
            board.edit(&mut rng, &mut delta);
            for window in [&mut stepwise, &mut scratch, &mut damaged] {
                window.apply(&delta);
            }
        }
        scratch.set_encode_mode(EncodeMode::PerRun);
        scratch.set_encode_mode(EncodeMode::Layered);
        let report = stepwise.render_full(&target_a);
        scratch.render_full(&target_b);
        damaged.render(&target_c);
        assert_eq!(
            stepwise.layers(),
            scratch.layers(),
            "frame {frame}: the layers differ"
        );
        assert_eq!(
            damaged.layers(),
            scratch.layers(),
            "frame {frame}: the damaged window's layers differ"
        );
        if report.groups_kept > 0 {
            keeping += 1;
            seeded += u32::from(report.layer_writes > 0);
        }
        if frame % CHECK_EVERY == 0 {
            let (a, b, c) = (
                target_a.read_pixels(&shared),
                target_b.read_pixels(&shared),
                target_c.read_pixels(&shared),
            );
            assert_eq!(differing(&a, &b), 0, "frame {frame}: the pixels differ");
            assert_eq!(
                differing(&c, &b),
                0,
                "frame {frame}: the damaged window's pixels differ"
            );
        }
    }
    eprintln!("{keeping} cuts kept groups whole, {seeded} of them with layer writes");
    assert!(
        keeping >= 50 && seeded >= 25,
        "{keeping} keeping, {seeded} seeded"
    );
}

/// The frames of key edits [`board_work`] reads first: 12 of each kind.
const KEY_FRAMES: usize = 36;

/// The work ([`work`]) of 12 frames of each edit that layers from what
/// changed (a key moved, a chassis moved, a key's face reshaped in place),
/// then of the content's viewport a step narrower and the hairs' row a
/// step across (each the entry of a container with several groups; the
/// hairs stay over the content, so the root's overlaps hold), on a board
/// of `keys` keys; before them, the group visits of the structural frame
/// and of the first frame after it that changes a container's entry (key
/// 50 moved: the chain's walk); after them, the work of the three edits
/// on key 95, in the last content group (14 keys on a board of 100, 914 on
/// one of 1,000).
fn board_work(keys: usize) -> ([u32; 2], Vec<Work>, Vec<Work>) {
    let shared = common::shared();
    let mut board = Board::grid(keys);
    let mut window = WindowRenderer::new(&shared, board.config());
    let target = RetainedTarget::new(&shared, WIDTH, HEIGHT);
    window.apply(&board.full());
    let structural = window.render_full(&target).groups_visited;
    let mut delta = FrameDelta::new();
    board.at[50][1] += 1.5;
    board.write_key_rows(&mut delta, 50);
    window.apply(&delta);
    let first = window.render_full(&target).groups_visited;
    let mut frames = Vec::new();
    for frame in 0..KEY_FRAMES {
        delta.reset();
        let index = (frame * 7) % 40;
        match frame % 3 {
            0 => {
                board.at[index][1] += 1.5;
                board.write_key_rows(&mut delta, index);
            }
            1 => {
                board.chassis[index][0] += 1.0;
                board.write_key_rows(&mut delta, index);
            }
            _ => {
                board.face[index][0] += 2.0;
                board.write_key(&mut delta, index);
            }
        }
        window.apply(&delta);
        frames.push(work(&window.render_full(&target)));
    }
    let mut last = Vec::new();
    for edit in 0..5 {
        delta.reset();
        match edit {
            0 => {
                board.view -= 2.0;
                board.write_scroll(&mut delta);
            }
            1 => {
                board.hairs += 1.5;
                board.write_hairs_row(&mut delta);
            }
            2 => {
                board.at[95][1] += 1.5;
                board.write_key_rows(&mut delta, 95);
            }
            3 => {
                board.chassis[95][0] += 1.0;
                board.write_key_rows(&mut delta, 95);
            }
            _ => {
                board.face[95][0] += 2.0;
                board.write_key(&mut delta, 95);
            }
        }
        window.apply(&delta);
        let done = work(&window.render_full(&target));
        if edit < 2 {
            frames.push(done)
        } else {
            last.push(done)
        }
    }
    ([structural, first], frames, last)
}

/// A key moved, a chassis moved or a face reshaped, the content's
/// viewport resized and the hairs' row moved each do the same work and
/// visit the same groups on a board of 100 keys and of 1,000: the
/// incremental layering's work follows what changed, not how many groups
/// the window holds. In the last content group, which grows with the
/// board, a key's edits visit the same groups and walk at most 16 entries.
/// A structural frame visits every group twice (layers and bases: the
/// counter counts), the first container entry change after it every group
/// once more (the chain's walk, counted), and every edit visits at least
/// two groups (the positive control).
#[test]
fn a_key_edit_visits_the_same_groups_on_a_board_ten_times_larger() {
    let ([small_whole, small_first], small, small_last) = board_work(100);
    let ([large_whole, large_first], large, large_last) = board_work(1_000);
    for (keys, whole, first) in [
        (100, small_whole, small_first),
        (1_000, large_whole, large_first),
    ] {
        assert!(whole >= 2 * keys, "{keys} keys: {whole}");
        assert!(first >= whole / 2, "{keys} keys: {first} after {whole}");
    }
    assert_eq!((small_last.len(), large_last.len()), (3, 3));
    for (small, large) in small_last.iter().zip(&large_last) {
        assert_eq!(small.3, large.3, "{small_last:?} against {large_last:?}");
        assert!(
            small.2 <= 16 && large.2 <= 16 && (2..=16).contains(&large.3),
            "{small_last:?} against {large_last:?}"
        );
    }
    assert_eq!(small, large);
    assert_eq!(large.len(), KEY_FRAMES + 2);
    let (keys, containers) = large.split_at(KEY_FRAMES);
    assert!(
        keys.iter()
            .all(|&(_, _, _, visits)| (2..=16).contains(&visits)),
        "{keys:?}"
    );
    // The viewport and the hairs: the groups their containers' entries
    // reach (18 and 17 when written), alike on either board.
    assert!(
        containers
            .iter()
            .all(|&(_, _, walked, visits)| walked >= 2 && visits >= 2),
        "{containers:?}"
    );
}

/// One segment of a [`Carry`] scene: its id, its place in painter's order
/// and its records.
#[derive(Clone)]
struct Piece {
    id: u32,
    generation: u32,
    order: u64,
    stretches: Vec<Stretch>,
}

/// A scene for the cut's carry (F-764 A1, F-789): rows, and segments by id.
/// Row 1, a transform under the root, is the parent `P`; the cases put a
/// child group in it among its runs.
#[derive(Clone)]
struct Carry {
    rows: Vec<RowLocal>,
    pieces: Vec<Piece>,
}

/// The pieces every [`Carry`] scene holds: `F`, a quad on row 1 left of
/// the child's place; `R`, a line on row 1 over the child's place, after
/// it (another kind than the child's quads: its layer is the child's plus
/// one where they meet); and 70 small quads on row 1 below, apart from
/// everything, so `P` holds more than 64 entries (a pass over it whole
/// counts as a fallback) and a change or two stay under a quarter of them.
fn carry_pieces() -> Vec<Piece> {
    let on = |index: u32| RowIndex::new(index).expect("small");
    let fill = |shade: u8| Paint::Literal(Color::rgba(shade, 90, 255 - shade, 170));
    let mut pieces = vec![
        Piece {
            id: 0,
            generation: 0,
            order: 0,
            stretches: vec![Stretch::Quads(vec![QuadRec::new(
                [0.0, 0.0, 20.0, 20.0],
                fill(40),
                on(1),
            )])],
        },
        Piece {
            id: 2,
            generation: 0,
            order: 20,
            stretches: vec![Stretch::Lines(vec![LineRec::new(
                [35.0, 10.0],
                [45.0, 10.0],
                2.0,
                fill(220),
                on(1),
            )])],
        },
    ];
    for at in 0..70u32 {
        let (x, y) = ((at % 10) as f32 * 14.0, 60.0 + (at / 10) as f32 * 7.0);
        pieces.push(Piece {
            id: 20 + at,
            generation: 0,
            order: 100 + u64::from(at),
            stretches: vec![Stretch::Quads(vec![QuadRec::new(
                [x, y, x + 10.0, y + 4.0],
                fill(60 + at as u8),
                on(1),
            )])],
        });
    }
    pieces
}

impl Carry {
    fn header(piece: &Piece) -> SegmentHeader {
        SegmentHeader {
            id: SegmentId::new(piece.id, piece.generation).expect("small"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: piece.order,
            clip_group: 0,
        }
    }

    fn write(delta: &mut FrameDelta, piece: &Piece) {
        let mut segment = delta.begin_segment(Self::header(piece));
        for stretch in &piece.stretches {
            match stretch {
                Stretch::Quads(quads) => segment.push(quads),
                Stretch::Lines(lines) => segment.push(lines),
                Stretch::Effect(e) => segment.push(std::slice::from_ref(e)),
            }
        }
        segment.finish();
    }

    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for (index, local) in self.rows.iter().enumerate() {
            delta.write_row(PropId::new(index as u32, 0).expect("small"), *local);
        }
        for piece in &self.pieces {
            Self::write(&mut delta, piece);
        }
        delta
            .write_palette(0, &[PaletteEntry::from_color(Color::rgb(9, 9, 9))])
            .expect("fits");
        delta
    }

    /// The delta from `self` to `next`: the rows that differ, the pieces
    /// gone, and the pieces new or of a new order (moved). A piece is never
    /// changed in place under its id.
    fn to(&self, next: &Self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        for (index, local) in next.rows.iter().enumerate() {
            if self.rows.get(index) != Some(local) {
                delta.write_row(PropId::new(index as u32, 0).expect("small"), *local);
            }
        }
        for piece in &self.pieces {
            if !next
                .pieces
                .iter()
                .any(|other| (other.id, other.generation) == (piece.id, piece.generation))
            {
                delta.remove_segment(Self::header(piece).id);
            }
        }
        for piece in &next.pieces {
            if !self.pieces.iter().any(|old| {
                (old.id, old.generation, old.order) == (piece.id, piece.generation, piece.order)
            }) {
                Self::write(&mut delta, piece);
            }
        }
        delta
    }
}

/// A stretch of one quad on row `on` of a [`Carry`] scene.
fn carry_quad(rect: [f32; 4], shade: u8, on: u32) -> Stretch {
    let fill = Paint::Literal(Color::rgba(shade, 90, 255 - shade, 170));
    Stretch::Quads(vec![QuadRec::new(
        rect,
        fill,
        RowIndex::new(on).expect("small"),
    )])
}

/// A transform under `parent`, `y` down.
fn carry_affine(parent: u32, y: f32) -> RowLocal {
    RowLocal::new(row(parent), RowKind::Affine).with_translation(0.0, y)
}

impl Carry {
    /// Row 0 the root, row 1 `P` and then `more`; [`carry_pieces`] and
    /// then `more`.
    fn of(more_rows: &[RowLocal], more: Vec<Piece>) -> Self {
        let mut rows = vec![
            common::root_row(1.0, 0.0, 0.0),
            RowLocal::new(row(0), RowKind::Affine).with_translation(10.0, 10.0),
        ];
        rows.extend_from_slice(more_rows);
        let mut pieces = carry_pieces();
        pieces.extend(more);
        Self { rows, pieces }
    }

    /// Without the piece `id`.
    fn without(&self, id: u32) -> Self {
        let mut scene = self.clone();
        scene.pieces.retain(|piece| piece.id != id);
        scene
    }
}

/// A [`carry_case`]: its name, the scene before and after the cut, whether
/// the child (or a child of it) is carried across it (`None` where the
/// case does not turn on that), and whether a group of more than 64
/// entries is layered whole on it (a counted fallback: a group a run left,
/// a cascade) rather than through the marked pass.
struct CarryCase {
    what: &'static str,
    before: Carry,
    after: Carry,
    carried: Option<bool>,
    whole: bool,
}

fn carry_piece(id: u32, order: u64, stretches: Vec<Stretch>) -> Piece {
    Piece {
        id,
        generation: 0,
        order,
        stretches,
    }
}

/// A stretch of one line on row `on` of a [`Carry`] scene.
fn carry_line(from: [f32; 2], to: [f32; 2], shade: u8, on: u32) -> Stretch {
    let fill = Paint::Literal(Color::rgba(shade, 90, 75, 170));
    Stretch::Lines(vec![LineRec::new(
        from,
        to,
        2.0,
        fill,
        RowIndex::new(on).expect("small"),
    )])
}

/// The child `H`: one quad on row 2, a transform in `P`, under `R`.
fn carry_base() -> Carry {
    Carry::of(
        &[carry_affine(1, 0.0)],
        vec![carry_piece(
            1,
            10,
            vec![carry_quad([30.0, 0.0, 50.0, 20.0], 120, 2)],
        )],
    )
}

/// 70 entries on row `on` in a chain across `P` at `y`, from order 301:
/// quads and lines in turn, each over the five before it, so each one's
/// offset is one more than the one before.
fn carry_chain(on: u32, y: f32) -> Vec<Piece> {
    (0..70u32)
        .map(|at| {
            let x = 20.0 + at as f32;
            let stretch = if at % 2 == 0 {
                carry_quad([x, y, x + 6.0, y + 4.0], 30 + at as u8, on)
            } else {
                carry_line([x, y + 2.0], [x + 6.0, y + 2.0], 30 + at as u8, on)
            };
            carry_piece(200 + at, 301 + u64::from(at), vec![stretch])
        })
        .collect()
}

/// A [`Carry`] scene whose `P` holds, after its own 72 runs, a chain of 70
/// child groups (rows 2 to 71, transforms in `P`) one after another in
/// painter's order: each one quad or line, in turn, over the five before
/// it, so each one's offset in `P` is one more than the one before. With
/// `tall`, the first child paints a quad, a line and a quad (its profile two
/// layers taller where the second child meets it).
fn carry_group_chain(tall: bool) -> Carry {
    let rows: Vec<RowLocal> = (0..70).map(|_| carry_affine(1, 0.0)).collect();
    let pieces = (0..70u32)
        .map(|at| {
            let (x, y, on) = (20.0 + at as f32, 40.0, 2 + at);
            let quad = carry_quad([x, y, x + 6.0, y + 4.0], 30 + at as u8, on);
            let line = carry_line([x, y + 2.0], [x + 6.0, y + 2.0], 30 + at as u8, on);
            let stretches = match (at, tall) {
                (0, true) => vec![
                    quad,
                    carry_line([x, y + 1.0], [x + 6.0, y + 1.0], 200, on),
                    carry_quad([x + 1.0, y, x + 5.0, y + 4.0], 220, on),
                ],
                _ if at % 2 == 0 => vec![quad],
                _ => vec![line],
            };
            carry_piece(200 + at, 301 + u64::from(at), stretches)
        })
        .collect();
    Carry::of(&rows, pieces)
}

/// The chain of [`carry_group_chain`]: its first child grows two layers
/// taller (a cut: its segment gains runs; one seed), so every child after
/// it rises after it. The window layering from the changes takes the marked
/// pass until it has layered a quarter of `P`'s entries and finishes with
/// the full pass from its cursor (F-764 A1's bound), whose stretches of
/// children share queries from the middle of `P` (F-770): the same layers
/// as a window layering whole, and both the per-run reference's pixels.
#[test]
fn a_cascade_down_a_chain_of_child_groups_draws_as_the_per_run_reference() {
    let shared = common::shared();
    let config = WindowConfig {
        max_rows: 128,
        ..config()
    };
    let mut stepwise = WindowRenderer::new(&shared, config);
    let mut layered = WindowRenderer::new(&shared, config);
    let mut reference = WindowRenderer::new(&shared, config);
    reference.set_encode_mode(EncodeMode::PerRun);
    let targets = [
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
    ];
    let (before, after) = (carry_group_chain(false), carry_group_chain(true));
    // The first child's segment written again, with its two new runs.
    let mut edit = FrameDelta::new();
    let first = after.pieces.iter().find(|piece| piece.id == 200);
    Carry::write(&mut edit, first.expect("the first child"));
    for (frame, delta) in [before.full(), edit].into_iter().enumerate() {
        for window in [&mut stepwise, &mut layered, &mut reference] {
            window.apply(&delta);
        }
        layered.set_encode_mode(EncodeMode::PerRun);
        layered.set_encode_mode(EncodeMode::Layered);
        let report = stepwise.render_full(&targets[0]);
        layered.render_full(&targets[1]);
        reference.render_full(&targets[2]);
        assert_eq!(stepwise.layers(), layered.layers(), "the layers differ");
        let [a, b, c] = targets.each_ref().map(|target| target.read_pixels(&shared));
        assert!(a.chunks(4).any(|p| p != [0; 4]), "the chain draws");
        assert_eq!(differing(&a, &c), 0, "the pixels differ from the reference");
        assert_eq!(differing(&b, &c), 0, "the whole layering differs");
        if frame == 1 {
            // Every child rose, the marked pass stopped at a quarter, and
            // the rest shared queries: about 36 marked entries' queries and
            // 3 stretches' (39 when written), where a query a child would
            // make 70.
            assert!(
                report.layer_fallbacks > 0
                    && report.layer_writes >= 70
                    && report.layer_queries < 50,
                "{report:?}"
            );
        }
    }
}

/// An effect on row 1 at `order`, over the child's place.
fn carry_effect(order: u64) -> Piece {
    let effect = EffectRec::new(
        [28.0, 4.0, 58.0, 24.0],
        0,
        0,
        RowIndex::new(1).expect("small"),
    );
    carry_piece(16, order, vec![Stretch::Effect(effect)])
}

fn carry_cases_moved() -> Vec<CarryCase> {
    let mut cases = Vec::new();
    // Its row moves off `R` in the frame a segment is added.
    let mut moved = carry_base();
    moved.rows[2] = carry_affine(1, 30.0);
    moved.pieces.push(carry_piece(
        13,
        200,
        vec![carry_quad([140.0, 60.0, 148.0, 64.0], 50, 1)],
    ));
    cases.push(CarryCase {
        what: "a child's entry moves",
        before: carry_base(),
        after: moved,
        carried: Some(true),
        whole: false,
    });
    // Its row goes from one transform in `P` to another, at the same depth.
    let parented = |under: u32| {
        Carry::of(
            &[
                carry_affine(1, 0.0),
                carry_affine(1, 30.0),
                carry_affine(under, 0.0),
            ],
            vec![carry_piece(
                1,
                10,
                vec![carry_quad([30.0, 0.0, 50.0, 20.0], 120, 4)],
            )],
        )
    };
    cases.push(CarryCase {
        what: "a child is reparented",
        before: parented(2),
        after: parented(3),
        carried: Some(false),
        whole: false,
    });
    // It goes after `R` in painter's order.
    let mut reordered = carry_base();
    reordered.pieces[2 + 70].order = 25;
    cases.push(CarryCase {
        what: "a child moves past R",
        before: carry_base(),
        after: reordered,
        carried: Some(false),
        whole: false,
    });
    // Its profile rises inside its footprint: a line over its quad, a quad
    // over the line, both inside it.
    let mut risen = carry_base();
    risen.pieces.push(carry_piece(
        14,
        11,
        vec![carry_line([33.0, 5.0], [47.0, 15.0], 180, 2)],
    ));
    risen.pieces.push(carry_piece(
        15,
        12,
        vec![carry_quad([34.0, 4.0, 46.0, 16.0], 90, 2)],
    ));
    cases.push(CarryCase {
        what: "a child's profile rises",
        before: carry_base(),
        after: risen,
        carried: Some(true),
        whole: false,
    });
    // A run of `P` (an opacity row in it) goes into a transform in `P` off
    // `R` through the rows alone.
    let flat = |parent: u32| {
        let mut faded = RowLocal::new(row(parent), RowKind::Opacity);
        faded.opacity = 0.8;
        Carry::of(
            &[carry_affine(1, 30.0), faded],
            vec![carry_piece(
                1,
                10,
                vec![carry_quad([30.0, 0.0, 50.0, 20.0], 120, 3)],
            )],
        )
    };
    cases.push(CarryCase {
        what: "a run's container changes",
        before: flat(1),
        after: flat(2),
        carried: Some(false),
        whole: false,
    });
    cases
}

fn carry_cases_split() -> Vec<CarryCase> {
    let mut cases = Vec::new();
    // A run left behind by a split: `w` (a quad over the child's place) is
    // in the group `F` opens; `F` and a root run `z` move after it by their
    // own order edits, so `w` opens a group of its own and the group `F`
    // opens, under its old key, no longer holds it.
    let split = |child: bool, f: u64, z: u64| {
        let mut scene = Carry::of(
            &[carry_affine(1, 0.0)],
            vec![
                carry_piece(3, 5, vec![carry_quad([30.0, 0.0, 50.0, 20.0], 160, 1)]),
                carry_piece(4, z, vec![carry_quad([120.0, 100.0, 130.0, 110.0], 99, 0)]),
            ],
        );
        if child {
            scene.pieces.push(carry_piece(
                1,
                10,
                vec![carry_line([33.0, 10.0], [47.0, 10.0], 120, 2)],
            ));
        }
        scene.pieces[0].order = f;
        scene
    };
    cases.push(CarryCase {
        what: "a run is left behind by a split",
        before: split(false, 0, 1000),
        after: split(false, 7, 6),
        carried: None,
        whole: true,
    });
    cases.push(CarryCase {
        what: "a child's group is left behind by a split",
        before: split(true, 0, 1000),
        after: split(true, 7, 6),
        carried: None,
        whole: true,
    });
    // The child's segment is removed and written again at a new
    // generation (its index reused in the same cut), its quad off `R`. Its
    // opening run is new, but it is carried in its place: `P`'s entries are
    // the last cut's, by identity and in order, so the new child is
    // measured against the old one there and seeds `P` with the old
    // footprint (F-764 A2).
    let mut reused = carry_base();
    reused.pieces[2 + 70] = Piece {
        id: 1,
        generation: 1,
        order: 10,
        stretches: vec![carry_quad([0.0, 30.0, 4.0, 34.0], 120, 2)],
    };
    cases.push(CarryCase {
        what: "a child's segment index is reused",
        before: carry_base(),
        after: reused,
        carried: Some(true),
        whole: false,
    });
    // An effect before the child: the child's parent is opened after the
    // effect, under another key, so the child is not carried.
    let mut before = carry_base();
    before.pieces.push(carry_effect(5));
    cases.push(CarryCase {
        what: "an effect is added before a child",
        before: carry_base(),
        after: before,
        carried: Some(false),
        whole: true,
    });
    // An effect after the carried child closes its group there; then the
    // effect goes.
    let mut effect = carry_base();
    effect.pieces.push(carry_effect(15));
    cases.push(CarryCase {
        what: "an effect is added after a child",
        before: carry_base(),
        after: effect.clone(),
        carried: Some(true),
        whole: true,
    });
    cases.push(CarryCase {
        what: "an effect after a child goes",
        before: effect,
        after: carry_base(),
        carried: Some(true),
        whole: true,
    });
    // A line before a chain of 70 entries in `P` raises its first: every
    // later one rises, and the marked pass goes whole past a quarter.
    let mut chained = carry_base();
    chained.pieces.extend(carry_chain(1, 40.0));
    let mut raised = chained.clone();
    raised.pieces.push(carry_piece(
        17,
        300,
        vec![carry_line([18.0, 42.0], [26.0, 42.0], 200, 1)],
    ));
    cases.push(CarryCase {
        what: "a change cascades down a chain",
        before: chained,
        after: raised,
        carried: Some(true),
        whole: true,
    });
    cases
}

/// The cases of [`carry_case`].
fn carry_cases() -> Vec<CarryCase> {
    let mut cases = Vec::new();
    // It leaves: `R` owes it nothing.
    cases.push(CarryCase {
        what: "a child leaves",
        before: carry_base(),
        after: carry_base().without(1),
        carried: Some(false),
        whole: false,
    });
    // It shrinks off `R`: its opening run stays, a later segment of it goes.
    let shrinking = Carry::of(
        &[carry_affine(1, 0.0)],
        vec![
            carry_piece(1, 10, vec![carry_quad([0.0, 30.0, 4.0, 34.0], 120, 2)]),
            carry_piece(12, 11, vec![carry_quad([30.0, 0.0, 50.0, 20.0], 140, 2)]),
        ],
    );
    cases.push(CarryCase {
        what: "a child shrinks",
        before: shrinking.clone(),
        after: shrinking.without(12),
        carried: Some(true),
        whole: false,
    });
    // Nested as a key and its chassis: the chassis shrinks off `R`.
    let nested = Carry::of(
        &[carry_affine(1, 0.0), carry_affine(2, 0.0)],
        vec![
            carry_piece(
                1,
                10,
                vec![
                    carry_quad([0.0, 30.0, 4.0, 34.0], 120, 2),
                    carry_quad([0.0, 40.0, 4.0, 44.0], 130, 3),
                ],
            ),
            carry_piece(12, 11, vec![carry_quad([30.0, 0.0, 50.0, 20.0], 140, 3)]),
        ],
    );
    cases.push(CarryCase {
        what: "a nested child shrinks",
        before: nested.clone(),
        after: nested.without(12),
        carried: Some(true),
        whole: false,
    });
    cases.extend(carry_cases_moved());
    cases.extend(carry_cases_split());
    cases
}

/// A cut that changes a child group in a parent of runs (F-764 A1, F-789),
/// the case [`carry_cases`] names `what`: it leaves a fresh build's layers
/// and pixels; through the marked pass in the parent, which then layers
/// under a quarter of the entries a fresh build layers (no fallback: the
/// parent holds more than 64 entries, and a fresh build's update counts
/// one), or, where the case says so, with a group layered whole (a
/// fallback); and a case that keeps the child carries it.
fn carry_case(what: &str) {
    let case = carry_cases()
        .into_iter()
        .find(|case| case.what == what)
        .expect("a case");
    let shared = common::shared();
    let mut stepwise = WindowRenderer::new(&shared, config());
    let mut scratch = WindowRenderer::new(&shared, config());
    let targets = [
        &RetainedTarget::new(&shared, WIDTH, HEIGHT),
        &RetainedTarget::new(&shared, WIDTH, HEIGHT),
    ];
    step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &case.before.full(),
        &format!("{what}: the full frame"),
    );
    let [report, whole] = step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &case.before.to(&case.after),
        what,
    );
    // A cut visits every group for the layers, as a fresh build does, but
    // those it keeps whole (F-764 A2); its visits for the absolute layers
    // are apart (F-771 step 3).
    assert_eq!(
        report.groups_visited - stepwise.groups_rebased() + report.groups_kept,
        whole.groups_visited - scratch.groups_rebased(),
        "{what}: not a cut: {:?} against {:?}",
        work(&report),
        work(&whole)
    );
    assert!(
        whole.layer_fallbacks > 0,
        "{what}: a fresh build counts none"
    );
    // An update that layers every group whole reuses nothing.
    assert_eq!(whole.entries_carried, 0, "{what}: a fresh build carried");
    if case.whole {
        assert!(
            report.layer_fallbacks > 0,
            "{what}: no group was layered whole"
        );
    } else {
        assert!(
            report.layer_fallbacks == 0 && report.layer_writes * 4 < whole.layer_writes,
            "{what}: the parent was layered whole ({} fallbacks; {} layer writes, fresh {})",
            report.layer_fallbacks,
            report.layer_writes,
            whole.layer_writes
        );
    }
    // Every cut carries `P`'s entry and its parent's (the root row is
    // a transform too); a case that keeps the child carries more.
    if let Some(carried) = case.carried {
        assert!(
            report.entries_carried >= 2 && (report.entries_carried > 2) == carried,
            "{what}: {} entries carried",
            report.entries_carried
        );
    }
}

#[test]
fn a_child_group_that_leaves_on_a_cut_layers_as_from_scratch() {
    carry_case("a child leaves");
}

#[test]
fn a_child_group_that_shrinks_on_a_cut_layers_as_from_scratch() {
    carry_case("a child shrinks");
}

#[test]
fn a_child_group_whose_entry_moves_on_a_cut_layers_as_from_scratch() {
    carry_case("a child's entry moves");
}

#[test]
fn a_child_group_reparented_on_a_cut_layers_as_from_scratch() {
    carry_case("a child is reparented");
}

#[test]
fn a_child_group_moved_past_a_run_layers_as_from_scratch() {
    carry_case("a child moves past R");
}

#[test]
fn a_child_group_whose_profile_rises_on_a_cut_layers_as_from_scratch() {
    carry_case("a child's profile rises");
}

#[test]
fn a_run_whose_container_changes_through_the_rows_layers_as_from_scratch() {
    carry_case("a run's container changes");
}

#[test]
fn a_nested_child_group_that_shrinks_on_a_cut_layers_as_from_scratch() {
    carry_case("a nested child shrinks");
}

#[test]
fn a_run_left_behind_by_a_split_layers_as_from_scratch() {
    carry_case("a run is left behind by a split");
}

#[test]
fn a_child_group_left_behind_by_a_split_layers_as_from_scratch() {
    carry_case("a child's group is left behind by a split");
}

#[test]
fn a_child_segment_index_reused_on_a_cut_layers_as_from_scratch() {
    carry_case("a child's segment index is reused");
}

#[test]
fn an_effect_added_after_a_carried_child_layers_as_from_scratch() {
    carry_case("an effect is added after a child");
}

#[test]
fn an_effect_added_before_a_child_layers_as_from_scratch() {
    carry_case("an effect is added before a child");
}

#[test]
fn an_effect_removed_after_a_carried_child_layers_as_from_scratch() {
    carry_case("an effect after a child goes");
}

#[test]
fn a_cascade_down_a_chain_on_a_cut_layers_the_rest_whole() {
    carry_case("a change cascades down a chain");
}

/// A cut that moves every filler of `P` (each segment written again, so
/// each vacates its footprint: more than a quarter of the entries) layers
/// every group whole, a fallback, and so reuses nothing: it reads no entry
/// carried, though the child kept its key and parent.
#[test]
fn a_cut_past_the_quarter_layers_whole_and_carries_nothing() {
    let shared = common::shared();
    let mut stepwise = WindowRenderer::new(&shared, config());
    let mut scratch = WindowRenderer::new(&shared, config());
    let targets = [
        &RetainedTarget::new(&shared, WIDTH, HEIGHT),
        &RetainedTarget::new(&shared, WIDTH, HEIGHT),
    ];
    let before = carry_base();
    step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &before.full(),
        "past the quarter: the full frame",
    );
    let mut after = carry_base();
    for piece in &mut after.pieces {
        if piece.id >= 20 {
            piece.order += 1_000;
        }
    }
    let [report, whole] = step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &before.to(&after),
        "past the quarter",
    );
    assert_eq!(
        report.groups_visited - stepwise.groups_rebased() + report.groups_kept,
        whole.groups_visited - scratch.groups_rebased(),
        "not a cut"
    );
    assert!(
        report.layer_fallbacks > 0 && report.entries_carried == 0,
        "{} fallbacks, {} entries carried",
        report.layer_fallbacks,
        report.entries_carried
    );
}

/// The chain of [`carry_chain`] in `P` behind the child `H`, its first
/// entry: a frame that moves `H`'s row off the chain (no cut) lowers every
/// entry of it; the marked pass goes whole past a quarter of `P`'s entries
/// (a fallback) and leaves a fresh build's layers and pixels.
#[test]
fn a_cascade_down_a_chain_without_a_cut_layers_the_rest_whole() {
    let shared = common::shared();
    let mut stepwise = WindowRenderer::new(&shared, config());
    let mut scratch = WindowRenderer::new(&shared, config());
    let targets = [
        &RetainedTarget::new(&shared, WIDTH, HEIGHT),
        &RetainedTarget::new(&shared, WIDTH, HEIGHT),
    ];
    let mut scene = Carry::of(
        &[carry_affine(1, 0.0)],
        vec![carry_piece(
            1,
            300,
            vec![
                carry_quad([14.0, 40.0, 22.0, 44.0], 120, 2),
                carry_line([14.0, 42.0], [22.0, 42.0], 150, 2),
            ],
        )],
    );
    scene.pieces.extend(carry_chain(1, 40.0));
    step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &scene.full(),
        "chain: the full frame",
    );
    let mut moved = scene.clone();
    moved.rows[2] = carry_affine(1, 40.0);
    let [report, whole] = step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &scene.to(&moved),
        "chain: H moved off",
    );
    assert!(
        report.footprint_writes * 4 < whole.footprint_writes,
        "a cut: {:?}",
        work(&report)
    );
    assert!(
        report.layer_fallbacks > 0,
        "the cascade stayed in the marked pass: {:?}",
        work(&report)
    );
}

/// Cuts that rewrite a segment of 300 runs on row 3 (a transform under
/// the root) with one run more or fewer, its runs written anew each time,
/// until the store's run table compacts, beside a child group in `P`
/// reshaped every fifth cut. A still segment of 1,200 runs on row 3 keeps
/// the vacated footprints under a quarter of the entries, so no cut
/// layers every group whole. Each leaves a fresh build's layers and
/// pixels, and most carry the child (with row 0's, `P`'s and row 3's
/// groups: four entries).
#[test]
fn cuts_through_a_run_table_compaction_layer_as_from_scratch() {
    let shared = common::shared();
    let mut stepwise = WindowRenderer::new(&shared, config());
    let mut scratch = WindowRenderer::new(&shared, config());
    let targets = [
        &RetainedTarget::new(&shared, WIDTH, HEIGHT),
        &RetainedTarget::new(&shared, WIDTH, HEIGHT),
    ];
    let runs = |id: u32, order: u64, n: usize, y: f32| {
        let stretches = (0..n)
            .map(|at| {
                let x = (at % 50) as f32 * 3.0;
                let y = y + (at / 50) as f32 * 1.5;
                if at % 2 == 0 {
                    carry_quad([x, y, x + 2.0, y + 1.0], 77, 3)
                } else {
                    carry_line([x, y], [x + 2.0, y], 20, 3)
                }
            })
            .collect();
        carry_piece(id, order, stretches)
    };
    let mut scene = Carry::of(
        &[carry_affine(1, 0.0), carry_affine(0, 0.0)],
        vec![carry_piece(
            1,
            10,
            vec![carry_quad([30.0, 0.0, 50.0, 20.0], 120, 2)],
        )],
    );
    scene.pieces.push(runs(60, 400, 1_200, 70.0));
    scene.pieces.push(runs(50, 500, 300, 100.0));
    step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &scene.full(),
        "compaction: the full frame",
    );
    let mut carried = 0;
    for frame in 0..260usize {
        let mut delta = FrameDelta::new();
        Carry::write(
            &mut delta,
            &runs(
                50,
                500,
                300 + frame % 2 + usize::from(frame % 7 == 0),
                100.0,
            ),
        );
        if frame % 5 == 0 {
            let h = if frame % 10 == 0 { 20.0 } else { 6.0 };
            Carry::write(
                &mut delta,
                &carry_piece(12, 11, vec![carry_quad([30.0, 0.0, 50.0, h], 140, 2)]),
            );
        }
        let [report, _] = step_both(
            &shared,
            [&mut stepwise, &mut scratch],
            targets,
            &delta,
            &format!("compaction frame {frame}"),
        );
        carried += u32::from(report.entries_carried >= 4);
    }
    let compactions = stepwise.counters().store.compactions;
    eprintln!("compaction: {carried} of 260 cuts carried the child; {compactions} compactions");
    assert!(compactions > 0, "no compaction");
    assert!(carried >= 200, "{carried} of 260 cuts carried the child");
}

/// Structural key edits (a rim added and dropped, an order edit, a key
/// removed and written again, a key's row flattened and back) on boards of
/// 100, 1,000 and 4,000 keys: each writes the same layers and layers the
/// same groups on every board (A1's and A2's targets: the work of a cut on
/// a key does not grow with the board), with no fallback, carries nearly
/// every child group and keeps nearly every group whole.
#[test]
fn a_structural_key_edit_layers_the_same_on_a_board_forty_times_larger() {
    let edits = [
        ("rim", 7usize),
        ("rim", 7),
        ("rim", 0),
        ("rim", 95),
        ("order", 20),
        ("remove", 33),
        ("back", 33),
        ("flat", 41),
        ("flat", 41),
    ];
    let mut writes: Vec<Vec<u32>> = Vec::new();
    let mut layered: Vec<Vec<u32>> = Vec::new();
    let mut rebased_all: Vec<Vec<u32>> = Vec::new();
    for keys in [100usize, 1_000, 4_000] {
        let shared = common::shared();
        let mut board = Board::grid(keys);
        let mut window = WindowRenderer::new(&shared, board.config());
        let target = RetainedTarget::new(&shared, WIDTH, HEIGHT);
        window.apply(&board.full());
        window.render_full(&target);
        let mut delta = FrameDelta::new();
        let mut these = Vec::new();
        let mut visits = Vec::new();
        let mut bases = Vec::new();
        for (what, index) in edits {
            delta.reset();
            match what {
                "rim" => {
                    board.rim[index] = !board.rim[index];
                    board.write_key(&mut delta, index);
                }
                "order" => {
                    board.order[index] = 2 * 30 + 2;
                    board.write_key(&mut delta, index);
                }
                "remove" => delta.remove_segment(board.header(index).id),
                "back" => board.write_key(&mut delta, index),
                _ => {
                    board.flat[index] = !board.flat[index];
                    board.write_key_rows(&mut delta, index);
                }
            }
            window.apply(&delta);
            let report = window.render_full(&target);
            // The visits for the absolute layers (F-771 step 3), and the
            // groups of the cut: those layered and those kept whole.
            let rebased = window.groups_rebased();
            let groups = report.groups_visited - rebased + report.groups_kept;
            assert!(
                report.layer_fallbacks == 0
                    && report.entries_carried * 10 >= groups * 9
                    && report.groups_kept * 10 >= groups * 9,
                "{keys} keys, {what} {index}: {} fallbacks, {} of {groups} groups carried, {} \
                 kept",
                report.layer_fallbacks,
                report.entries_carried,
                report.groups_kept
            );
            these.push(report.layer_writes);
            // The groups layered: the visits but the absolute pass's.
            visits.push(report.groups_visited - rebased);
            bases.push(rebased);
        }
        writes.push(these);
        layered.push(visits);
        rebased_all.push(bases);
    }
    assert!(
        layered.windows(2).all(|pair| pair[0] == pair[1]),
        "the groups layered grow with the board: {layered:?}"
    );
    assert!(
        writes.windows(2).all(|pair| pair[0] == pair[1]),
        "the layer writes grow with the board: {writes:?}"
    );
    // A cut brings the absolute layers up to date from the groups it
    // changed, not the board's (F-771 step 3): a rim or a flattened row
    // whose groups keep their size rebases as many groups on every board.
    // A group the cut layers is rebased whole, each child visited, and a
    // rim edit layers the content's group that holds the key: for key 95
    // the last of them (keys 86 on, after the hairs' last segment), which
    // grows with the board and which the cut walks already. A sort walks
    // the list: the order edit, the removal and the key written back
    // rebase every group.
    for edit in [0, 1, 2, 7, 8] {
        assert!(
            rebased_all
                .windows(2)
                .all(|pair| pair[0][edit] == pair[1][edit]),
            "edit {edit}: the groups rebased grow with the board: {rebased_all:?}"
        );
    }
    // The rim of key 95 rebases the keys of its content group, and as many
    // groups besides on every board.
    let past = |bases: &[u32], keys: usize| i64::from(bases[3]) - keys as i64;
    assert!(
        rebased_all
            .windows(2)
            .zip([[100, 1_000], [1_000, 4_000]])
            .all(|(pair, [a, b])| past(&pair[0], a) == past(&pair[1], b)),
        "the rim of key 95 rebases more than its content group's keys: {rebased_all:?}"
    );
}

/// F-771 step 3, T1: the hover's shape. Each frame one key gains its rim
/// and another loses it, so the entries between them move by one and back,
/// on a scattered board whose keys overlap. The cut brings the absolute
/// layers up to date from the groups it changed, and they and the pixels
/// equal a fresh window's every frame. Without the keys' plates in the
/// content's groups those groups are kept, and a cut rebases under a tenth
/// of the groups a fresh build does; with them a key's edit layers its
/// content group whole, and the cut rebases its children, still fewer
/// groups than a fresh build. Groups kept whole and not rebased hold
/// nonzero bases (the hairs under the content raise its groups): a base
/// the cut did not carry would read 0.
#[test]
fn cancelling_rim_edits_rebase_from_the_changed_groups_as_from_scratch() {
    for plates in [false, true] {
        let shared = common::shared();
        let mut rng = Rng(0x0771_0003);
        let mut board = Board::scattered(300, &mut rng);
        board.plates = plates;
        let mut stepwise = WindowRenderer::new(&shared, board.config());
        let mut scratch = WindowRenderer::new(&shared, board.config());
        let (target_a, target_b) = (
            RetainedTarget::new(&shared, WIDTH, HEIGHT),
            RetainedTarget::new(&shared, WIDTH, HEIGHT),
        );
        let targets = [&target_a, &target_b];
        step_both(
            &shared,
            [&mut stepwise, &mut scratch],
            targets,
            &board.full(),
            "the full frame",
        );
        let mut delta = FrameDelta::new();
        let (mut light, mut based, mut fewer) = (0u32, 0u32, 0u32);
        for frame in 1..=40 {
            delta.reset();
            // One key without a rim gains it, one with a rim loses it.
            let gain = loop {
                let index = rng.below(300) as usize;
                if !board.rim[index] {
                    break index;
                }
            };
            let lose = loop {
                let index = rng.below(300) as usize;
                if board.rim[index] && index != gain {
                    break index;
                }
            };
            for (index, rim) in [(gain, true), (lose, false)] {
                board.rim[index] = rim;
                board.write_key(&mut delta, index);
            }
            step_both(
                &shared,
                [&mut stepwise, &mut scratch],
                targets,
                &delta,
                &format!("plates {plates}, frame {frame}"),
            );
            light += u32::from(stepwise.groups_rebased() * 10 < scratch.groups_rebased());
            based += u32::from(stepwise.kept_groups_based() > 0);
            fewer += u32::from(stepwise.groups_rebased() < scratch.groups_rebased());
        }
        eprintln!(
            "plates {plates}: {light} of 40 cuts rebased under a tenth of the groups; {based} \
             kept a group with a nonzero base, not rebased; {fewer} rebased fewer groups than \
             a fresh build"
        );
        assert_eq!(
            fewer, 40,
            "plates {plates}: a cut computed the layers whole"
        );
        assert!(
            based >= 36,
            "plates {plates}: {based} of 40 cuts kept a group with a nonzero base"
        );
        if !plates {
            assert!(
                light >= 32,
                "{light} of 40 cuts rebased under a tenth of the groups"
            );
        }
    }
}

/// F-771 step 3: a cut that lowers the top layer sizes the draw buckets
/// as a fresh build does. On a grid of 100 keys, none over another, one
/// key keeps a rim. First key 0, which the first hair crosses: its rim,
/// and the hair over it, are the highest entries. The frames that drop the
/// rim and give it back are cuts from the changed groups, which only raise
/// each epoch's highest layer; the lists' build computes it exactly first,
/// so the buckets fall and rise as a fresh build's (and the drop lowers
/// them, a positive control). Then the last key, after every hair in
/// painter's order: its rim alone is the highest entry (the content's
/// stretches between the hairs stack on one another through their shared
/// viewport, so a rim in an earlier stretch, under no hair, sets no top),
/// and its drop lowers the top with no other layer changing, which only
/// the cut can tell the build.
#[test]
fn a_cut_that_lowers_the_top_layer_sizes_the_buckets_as_from_scratch() {
    let shared = common::shared();
    let mut board = Board::grid(100);
    for index in 1..100 {
        board.rim[index] = false;
    }
    let mut stepwise = WindowRenderer::new(&shared, board.config());
    let mut scratch = WindowRenderer::new(&shared, board.config());
    let (target_a, target_b) = (
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
    );
    let targets = [&target_a, &target_b];
    step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &board.full(),
        "the full frame",
    );
    let mut delta = FrameDelta::new();
    for rimmed in [0, 99] {
        if rimmed != 0 {
            delta.reset();
            board.rim[0] = false;
            board.rim[rimmed] = true;
            board.write_key(&mut delta, 0);
            board.write_key(&mut delta, rimmed);
            step_both(
                &shared,
                [&mut stepwise, &mut scratch],
                targets,
                &delta,
                "the rim moved to the last key",
            );
        }
        let top = scratch.buckets_built();
        for frame in 1..=4 {
            delta.reset();
            board.rim[rimmed] = frame % 2 == 0;
            board.write_key(&mut delta, rimmed);
            let what = format!("key {rimmed}'s rim, frame {frame}");
            step_both(
                &shared,
                [&mut stepwise, &mut scratch],
                targets,
                &delta,
                &what,
            );
            assert!(
                stepwise.groups_rebased() < scratch.groups_rebased(),
                "{what}: the cut rebased every group"
            );
            assert_eq!(
                stepwise.buckets_built(),
                scratch.buckets_built(),
                "{what}: the buckets differ from a fresh build's"
            );
            if frame % 2 == 1 {
                assert!(
                    scratch.buckets_built() < top,
                    "{what}: dropping the rim lowered no layer"
                );
            } else {
                assert_eq!(scratch.buckets_built(), top, "{what}");
            }
        }
    }
}

/// F-771 step 3: windows that grow or shrink together. On a grid of 100
/// keys, each frame gives two or three keys a rim, then takes them back:
/// the entries between two such windows move by the sum of the windows
/// before them, so the splice moves them last first when they grow (first
/// first when they shrink), or one stretch overwrites the next before it
/// moves. Then frames that mix the two: the first keys of a frame gain
/// their rims and the later ones lose theirs, and the next frame takes it
/// all back, so one splice moves stretches up and down, whatever the
/// list's length does. Every cut rebases from the groups it changed, and
/// layers and pixels equal a fresh window's.
#[test]
fn rims_added_or_dropped_together_splice_as_from_scratch() {
    let shared = common::shared();
    let mut board = Board::grid(100);
    let mut stepwise = WindowRenderer::new(&shared, board.config());
    let mut scratch = WindowRenderer::new(&shared, board.config());
    let (target_a, target_b) = (
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
    );
    let targets = [&target_a, &target_b];
    step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &board.full(),
        "the full frame",
    );
    let mut delta = FrameDelta::new();
    for frame in 1..=20 {
        // Keys one past a multiple of 3 have no rim.
        let first = 3 * (frame % 10) + 1;
        let keys = if frame % 2 == 0 {
            vec![first, first + 30]
        } else {
            vec![first, first + 30, first + 60]
        };
        for rim in [true, false] {
            delta.reset();
            for &index in &keys {
                board.rim[index] = rim;
                board.write_key(&mut delta, index);
            }
            let what = format!("frame {frame}: keys {keys:?}, rims {rim}");
            step_both(
                &shared,
                [&mut stepwise, &mut scratch],
                targets,
                &delta,
                &what,
            );
            assert!(
                stepwise.groups_rebased() < scratch.groups_rebased(),
                "{what}: the cut computed the layers whole"
            );
        }
    }
    // The mixes: of a frame's keys, in painter's order, the first few gain
    // their rims (keys one past a multiple of 3) and the later ones lose
    // theirs (multiples of 3), then all the reverse.
    for frame in 1..=20 {
        let (gaining, losing) = [(1, 2), (2, 3), (3, 3), (3, 1), (2, 4)][frame % 5];
        let first = 3 * (frame % 10);
        let keys: Vec<(usize, bool)> = (0..gaining + losing)
            .map(|at| {
                let gains = at < gaining;
                (first + 12 * at + usize::from(gains), gains)
            })
            .collect();
        for back in [false, true] {
            delta.reset();
            for &(index, gains) in &keys {
                assert_eq!(board.rim[index], gains == back, "key {index}'s rim");
                board.rim[index] = gains != back;
                board.write_key(&mut delta, index);
            }
            let what = format!("mix {frame}: keys {keys:?}, taken back {back}");
            step_both(
                &shared,
                [&mut stepwise, &mut scratch],
                targets,
                &delta,
                &what,
            );
            assert!(
                stepwise.groups_rebased() < scratch.groups_rebased(),
                "{what}: the cut computed the layers whole"
            );
        }
    }
}

/// F-771 step 3: barriers and epochs. On a grid of 100 keys with an effect
/// after key 50's records (a barrier: two epochs), only keys 0 and 60 keep
/// their rims, each its epoch's highest entry (key 0 under the first hair).
/// Dropping and giving back either rim is a cut that rebases from the
/// groups it changed, and sizes each epoch's buckets as a fresh build does
/// (each drop lowers them, a positive control). An effect added after a
/// key's records or in place of its line, and each taken away, changes the
/// barriers: those cuts compute the layers whole. Layers and pixels equal a
/// fresh window's on every frame.
#[test]
fn a_cut_rebases_per_epoch_and_one_whose_barriers_change_computes_the_layers_whole() {
    let shared = common::shared();
    let mut board = Board::grid(100);
    for index in 0..100 {
        board.rim[index] = index == 0 || index == 60;
    }
    board.fx[50] = 2;
    let mut stepwise = WindowRenderer::new(&shared, board.config());
    let mut scratch = WindowRenderer::new(&shared, board.config());
    let (target_a, target_b) = (
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
    );
    let targets = [&target_a, &target_b];
    let [_, whole] = step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &board.full(),
        "the full frame",
    );
    assert_eq!(whole.effect_barriers, 1, "one barrier, two epochs");
    let top = scratch.buckets_built();
    let mut delta = FrameDelta::new();
    // (key, its rim, its effect, whether the cut rebases from the groups it
    // changed)
    let frames = [
        (60, false, 0, true),
        (60, true, 0, true),
        (0, false, 0, true),
        (0, true, 0, true),
        (20, false, 2, false),
        (30, false, 1, false),
        (20, false, 0, false),
        (30, false, 0, false),
        (0, false, 0, true),
    ];
    for (frame, (index, rim, fx, rebases)) in frames.into_iter().enumerate() {
        delta.reset();
        board.rim[index] = rim;
        board.fx[index] = fx;
        board.write_key(&mut delta, index);
        let what = format!("frame {frame}: key {index}, rim {rim}, effect {fx}");
        step_both(
            &shared,
            [&mut stepwise, &mut scratch],
            targets,
            &delta,
            &what,
        );
        let (rebased, fresh) = (stepwise.groups_rebased(), scratch.groups_rebased());
        if rebases {
            assert!(rebased < fresh, "{what}: the cut computed the layers whole");
        } else {
            assert_eq!(
                rebased, fresh,
                "{what}: a cut whose barriers changed rebased"
            );
        }
        assert_eq!(
            stepwise.buckets_built(),
            scratch.buckets_built(),
            "{what}: the buckets differ from a fresh build's"
        );
        if frame < 4 {
            let lower = !rim;
            assert_eq!(
                scratch.buckets_built() < top,
                lower,
                "{what}: the drop of a rim lowers its epoch's top layer"
            );
        }
    }
}

/// F-771 step 3: a window that keeps its length. On a scattered board of
/// 300 keys with their plates on the content row, each frame moves one
/// rim between its key's row and its chassis's: the key's segment keeps
/// its entries, and the plate's run in the content's group keeps its
/// identity and its layer in the window's place. Every cut rebases from
/// the groups it changed, and layers and pixels equal a fresh window's.
#[test]
fn a_rim_moved_between_rows_keeps_its_windows_layers_as_from_scratch() {
    let shared = common::shared();
    let mut rng = Rng(0x0771_0005);
    let mut board = Board::scattered(300, &mut rng);
    let mut stepwise = WindowRenderer::new(&shared, board.config());
    let mut scratch = WindowRenderer::new(&shared, board.config());
    let (target_a, target_b) = (
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
    );
    let targets = [&target_a, &target_b];
    step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &board.full(),
        "the full frame",
    );
    let mut delta = FrameDelta::new();
    for frame in 1..=30 {
        delta.reset();
        let index = 3 * rng.below(100) as usize;
        board.low[index] = !board.low[index];
        board.write_key(&mut delta, index);
        let what = format!("frame {frame}: key {index}");
        step_both(
            &shared,
            [&mut stepwise, &mut scratch],
            targets,
            &delta,
            &what,
        );
        assert!(
            stepwise.groups_rebased() < scratch.groups_rebased(),
            "{what}: the cut computed the layers whole"
        );
    }
}

/// A cut in the frame a plain row of `P` (an opacity row, no container)
/// moves (F-764 A2's council, Opus). `P`'s entries are the last cut's, by
/// identity and in order, and every run of `P` is clean but the three on
/// the moved row, whose footprints leave `R` (so `R` drops) and land on the
/// fillers (so they rise). `P` must not be kept whole: its runs on the
/// moved row are not clean. The added piece's id leaves `P`'s entries as
/// they were, so the keep test reaches the runs' rows.
#[test]
fn a_run_on_a_moved_plain_row_in_a_cut_layers_as_from_scratch() {
    let shared = common::shared();
    let mut stepwise = WindowRenderer::new(&shared, config());
    let mut scratch = WindowRenderer::new(&shared, config());
    let targets = [
        &RetainedTarget::new(&shared, WIDTH, HEIGHT),
        &RetainedTarget::new(&shared, WIDTH, HEIGHT),
    ];
    let plain = |y: f32| {
        let mut faded = RowLocal::new(row(1), RowKind::Opacity).with_translation(0.0, y);
        faded.opacity = 0.8;
        faded
    };
    let before = Carry::of(
        &[carry_affine(1, 0.0), plain(0.0)],
        vec![
            carry_piece(1, 10, vec![carry_quad([30.0, 0.0, 50.0, 20.0], 120, 2)]),
            carry_piece(
                13,
                15,
                vec![
                    carry_quad([34.0, 6.0, 46.0, 14.0], 70, 3),
                    carry_line([34.0, 10.0], [46.0, 10.0], 90, 3),
                    carry_quad([36.0, 7.0, 44.0, 13.0], 110, 3),
                ],
            ),
        ],
    );
    step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &before.full(),
        "plain row: the full frame",
    );
    let mut after = before.clone();
    after.rows[3] = plain(60.0);
    after.pieces.push(carry_piece(
        150,
        1_000,
        vec![carry_quad([140.0, 100.0, 150.0, 110.0], 77, 0)],
    ));
    let [report, whole] = step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &before.to(&after),
        "plain row moved in a cut",
    );
    assert_eq!(
        report.groups_visited - stepwise.groups_rebased() + report.groups_kept,
        whole.groups_visited - scratch.groups_rebased(),
        "not a cut"
    );
}

/// The reused child index of [`carry_cases_split`] in the same cut as a
/// same-count rewrite of a run of `P` (over `R`): `P` is not kept (a run of
/// it is stale), yet its entries are the last cut's, so the new child is
/// carried in its place inside a parent layered from its cached offsets
/// (F-764 A2's council, Opus).
#[test]
fn a_reused_child_beside_a_rewritten_run_of_p_layers_as_from_scratch() {
    let shared = common::shared();
    let mut stepwise = WindowRenderer::new(&shared, config());
    let mut scratch = WindowRenderer::new(&shared, config());
    let targets = [
        &RetainedTarget::new(&shared, WIDTH, HEIGHT),
        &RetainedTarget::new(&shared, WIDTH, HEIGHT),
    ];
    let mut before = carry_base();
    before.pieces.push(carry_piece(
        13,
        15,
        vec![carry_quad([36.0, 6.0, 44.0, 14.0], 70, 1)],
    ));
    step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &before.full(),
        "reused beside a rewrite: the full frame",
    );
    let mut after = before.clone();
    let h = after
        .pieces
        .iter()
        .position(|piece| piece.id == 1)
        .expect("H");
    after.pieces[h] = Piece {
        id: 1,
        generation: 1,
        order: 10,
        stretches: vec![carry_quad([0.0, 30.0, 4.0, 34.0], 120, 2)],
    };
    let mut delta = before.to(&after);
    // Piece 13 rewritten in place (same id, generation and order), its quad
    // off `R`: a same-count rewrite, its run stale.
    let rewritten = carry_piece(13, 15, vec![carry_quad([100.0, 30.0, 110.0, 36.0], 70, 1)]);
    Carry::write(&mut delta, &rewritten);
    let p13 = after
        .pieces
        .iter()
        .position(|piece| piece.id == 13)
        .expect("13");
    after.pieces[p13] = rewritten;
    let [report, whole] = step_both(
        &shared,
        [&mut stepwise, &mut scratch],
        targets,
        &delta,
        "reused beside a rewrite",
    );
    assert_eq!(
        report.groups_visited - stepwise.groups_rebased() + report.groups_kept,
        whole.groups_visited - scratch.groups_rebased(),
        "not a cut"
    );
    assert!(
        report.entries_carried > 2,
        "{} carried",
        report.entries_carried
    );
}

/// Three windows fed the same deltas (F-771 step 4a): one patching its cut
/// in the store's windows, one that only cuts, and one layering from
/// scratch every frame.
struct Trio {
    patching: WindowRenderer,
    cutting: WindowRenderer,
    scratch: WindowRenderer,
    /// A patching window drawn in damaged rects (its damage reads the
    /// patched groups' trees, roots and epochs).
    damaged: WindowRenderer,
    targets: [RetainedTarget; 4],
}

impl Trio {
    fn new(shared: &Arc<kui_render::DeviceShared>, config: WindowConfig) -> Self {
        let mut cutting = WindowRenderer::new(shared, config);
        cutting.set_cuts_only(true);
        Self {
            patching: WindowRenderer::new(shared, config),
            cutting,
            scratch: WindowRenderer::new(shared, config),
            damaged: WindowRenderer::new(shared, config),
            targets: [0; 4].map(|_| RetainedTarget::new(shared, WIDTH, HEIGHT)),
        }
    }

    /// `delta` applied to and drawn whole by all three: the layers and the
    /// entries' epochs (which a frame drawn in damaged rects reads) equal
    /// the scratch window's, and, with `pixels`, the pixels too. The
    /// patching and the cutting windows' reports.
    fn step(
        &mut self,
        shared: &kui_render::DeviceShared,
        delta: &FrameDelta,
        pixels: bool,
        what: &str,
    ) -> [FrameReport; 2] {
        self.step_all(shared, &[delta], pixels, what)
    }

    /// [`Self::step`] with `deltas` applied in turn before one frame.
    fn step_all(
        &mut self,
        shared: &kui_render::DeviceShared,
        deltas: &[&FrameDelta],
        pixels: bool,
        what: &str,
    ) -> [FrameReport; 2] {
        for window in [
            &mut self.patching,
            &mut self.cutting,
            &mut self.scratch,
            &mut self.damaged,
        ] {
            for delta in deltas {
                window.apply(delta);
            }
        }
        self.scratch.set_encode_mode(EncodeMode::PerRun);
        self.scratch.set_encode_mode(EncodeMode::Layered);
        let patched = self.patching.render_full(&self.targets[0]);
        let cut = self.cutting.render_full(&self.targets[1]);
        self.scratch.render_full(&self.targets[2]);
        self.damaged.render(&self.targets[3]);
        let fresh = self.scratch.layers();
        assert_eq!(self.patching.layers(), fresh, "{what}: the layers differ");
        assert_eq!(
            self.cutting.layers(),
            fresh,
            "{what}: the cutting window's layers differ"
        );
        assert_eq!(
            self.damaged.layers(),
            fresh,
            "{what}: the damaged window's layers differ"
        );
        let epochs = self.scratch.epochs();
        assert_eq!(self.patching.epochs(), epochs, "{what}: the epochs differ");
        assert_eq!(
            self.damaged.epochs(),
            epochs,
            "{what}: the damaged window's epochs differ"
        );
        if pixels {
            let [a, b, c, d] = [0, 1, 2, 3].map(|at| self.targets[at].read_pixels(shared));
            assert!(a.chunks(4).any(|p| p != [0; 4]), "{what}: the board draws");
            assert_eq!(differing(&a, &c), 0, "{what}: the pixels differ");
            assert_eq!(differing(&b, &c), 0, "{what}: the cut's pixels differ");
            assert_eq!(
                differing(&d, &c),
                0,
                "{what}: the damaged window's pixels differ"
            );
        }
        [patched, cut]
    }
}

/// A frame's work that a patched cut must leave as a cut leaves it, on the
/// frames after it with no structural change: footprints, offsets, entries
/// walked and queries. (Group visits differ: a patched cut keeps the
/// container chain a cut drops and walks again.)
fn quiet_work(report: &FrameReport) -> [u32; 5] {
    [
        report.footprint_writes,
        report.layer_writes,
        report.entries_walked,
        report.layer_queries,
        report.layer_fallbacks,
    ]
}

impl Board {
    /// Key `index` pressed or let go: its label onto its chassis row or
    /// back onto its own row (F-771 step 4a, the press's shape: the same
    /// runs, one on another row; the chassis's group appears in the key's
    /// group or goes, unless its rim is low there).
    fn press(&mut self, delta: &mut FrameDelta, index: usize) {
        self.up[index] = !self.up[index];
        self.write_key(delta, index);
    }

    /// One frame of presses (one to three keys, its rim low or back now and
    /// then), mostly with a key or a chassis moved, the content scrolled or
    /// the hairs' row moved in the same delta; now and then a frame of
    /// moves alone, or of a change a patch does not take (a rim added or
    /// dropped, a new order key, a key's row made an opacity row).
    fn press_edit(&mut self, rng: &mut Rng, delta: &mut FrameDelta) {
        delta.reset();
        let keys = self.keys as u64;
        let pick = |rng: &mut Rng| rng.below(keys) as usize;
        let roll = rng.below(100);
        if roll < 80 {
            for _ in 0..=rng.below(3) {
                let index = pick(rng);
                if self.live[index] && self.fx[index] == 0 {
                    if self.rim[index] && rng.below(4) == 0 {
                        self.low[index] = !self.low[index];
                        self.write_key(delta, index);
                    } else {
                        self.press(delta, index);
                    }
                }
            }
        }
        let index = pick(rng);
        match rng.below(10) {
            0..3 => {
                self.at[index][1] = (self.at[index][1] + Self::step(rng)).clamp(-10.0, 110.0);
                self.write_key_rows(delta, index);
            }
            3..5 => {
                self.chassis[index][0] =
                    (self.chassis[index][0] + Self::step(rng)).clamp(-6.0, 12.0);
                self.write_key_rows(delta, index);
            }
            5 => {
                self.scroll = (self.scroll + Self::step(rng)).clamp(-20.0, 20.0);
                self.write_scroll(delta);
            }
            6 => {
                self.hairs = if self.hairs > 80.0 {
                    rng.unit() * 20.0
                } else {
                    160.0 + rng.unit() * 20.0
                };
                self.write_hairs_row(delta);
            }
            _ => {}
        }
        if roll >= 96 && self.live[index] {
            match roll {
                96 => self.rim[index] = !self.rim[index],
                97 => self.order[index] = rng.below(2 * self.keys as u64 + 2),
                _ => {
                    self.flat[index] = !self.flat[index];
                    self.write_key_rows(delta, index);
                }
            }
            self.write_key(delta, index);
        }
    }
}

/// F-771 step 4a: presses (a key's label onto its chassis row or back, its
/// rim low or back), one to three a frame, with moves, scrolls and the
/// hairs' row in the same deltas, on a scattered board of 300 keys whose
/// keys draw only in their own rows, every 50th with an effect (a barrier:
/// a patch moves the later epochs' roots and opens groups in them). A
/// window that patches its cuts in the store's windows keeps a fresh
/// window's layers and epochs every frame, and its pixels every
/// [`CHECK_EVERY`] frames (its debug checks hold its groups, entries, row
/// index and chains to a cut's every patched frame). On every frame
/// without a structural change it does the work of a window that only
/// cuts: a row index or a chain a patch left wrong seeds other entries, or
/// misses some. Most presses patch: the others fall back for the reasons
/// the board gives them (a key after a hair opens the content's group
/// again; a rim added or dropped, an order key or a regroup), each
/// counted.
#[test]
fn presses_patch_the_cut_and_layer_as_from_scratch() {
    let shared = common::shared();
    let mut rng = Rng(0x0771_4a01);
    let mut board = Board::scattered(300, &mut rng);
    board.plates = false;
    for index in 0..board.keys {
        board.up[index] = index % 2 == 0;
    }
    for index in (25..board.keys).step_by(50) {
        board.fx[index] = 2;
    }
    let mut trio = Trio::new(&shared, board.config());
    trio.step(&shared, &board.full(), true, "the full frame");
    let mut delta = FrameDelta::new();
    let (mut patched, mut quiet, mut moved, mut based) = (0u32, 0u32, 0u64, 0u32);
    let mut fallbacks = std::collections::BTreeMap::<String, u32>::new();
    for frame in 1..=500 {
        board.press_edit(&mut rng, &mut delta);
        let what = format!("frame {frame}");
        let [report, cut] = trio.step(&shared, &delta, frame % CHECK_EVERY == 0, &what);
        if report.cut_patched {
            patched += 1;
            moved += u64::from(report.groups_moved);
            based = based.max(trio.patching.kept_groups_based());
            assert_eq!(report.cut_fallback, None, "{what}");
        } else if let Some(why) = report.cut_fallback {
            *fallbacks.entry(format!("{why:?}")).or_default() += 1;
        } else {
            quiet += 1;
            assert_eq!(
                quiet_work(&report),
                quiet_work(&cut),
                "{what}: the work differs from the cut's"
            );
        }
    }
    let counted: u64 = trio.patching.counters().encode.cut_fallbacks.total();
    eprintln!(
        "{patched} patched ({moved} groups moved), {quiet} quiet, fallbacks {fallbacks:?} \
         ({counted} counted)"
    );
    assert_eq!(
        trio.patching.counters().encode.cuts_patched,
        u64::from(patched)
    );
    // And the full frame's: the first is a reset.
    assert_eq!(counted, 1 + u64::from(fallbacks.values().sum::<u32>()));
    assert!(patched >= 250, "{patched} patched, fallbacks {fallbacks:?}");
    // The design's floor (F-771 section 4): at least 8 in 10 structural
    // frames patched, a version that always cuts failing it.
    let cut_again: u32 = fallbacks.values().sum();
    assert!(
        patched * 10 >= (patched + cut_again) * 8,
        "{patched} patched, fallbacks {fallbacks:?}"
    );
    assert!(quiet >= 20, "{quiet} quiet frames");
    assert!(
        fallbacks.contains_key("Opener") && fallbacks.contains_key("Count"),
        "{fallbacks:?}"
    );
    // The positive control of the kept bases: a patched frame keeps groups
    // whose base is not 0 (one carried as 0 would read wrong layers).
    assert!(based > 0, "no patched frame kept a group with a base");
}

/// The work of presses and releases on a grid board of `keys` keys, with
/// every key up and its rim on its own row: key 30 pressed (its chassis's
/// group opens in its group: a group more, after which every group moves
/// an index); key 31 pressed as key 30 is let go (one window of two
/// segments, whose shifts cancel); key 31 let go; key 35 pressed; key 37
/// pressed as key 35 is let go (the groups between move).
fn press_work(keys: usize) -> Vec<(Work, u32)> {
    let shared = common::shared();
    let mut board = Board::grid(keys);
    board.plates = false;
    board.up.fill(true);
    board.low.fill(false);
    let mut trio = Trio::new(&shared, board.config());
    trio.step(&shared, &board.full(), true, "the full frame");
    let mut delta = FrameDelta::new();
    let mut frames = Vec::new();
    for (frame, pressed) in [&[30][..], &[31, 30], &[31], &[35], &[37, 35]]
        .into_iter()
        .enumerate()
    {
        delta.reset();
        for &index in pressed {
            board.press(&mut delta, index);
        }
        let what = format!("{keys} keys, frame {frame}: {pressed:?}");
        let [report, _] = trio.step(&shared, &delta, true, &what);
        assert!(report.cut_patched, "{what}: {:?}", report.cut_fallback);
        // Each key's group carried in its place.
        assert!(
            report.entries_carried as usize >= pressed.len(),
            "{what}: {report:?}"
        );
        frames.push((work(&report), report.groups_moved));
    }
    frames
}

/// F-771 step 4a, the per-change property: a press, a release, and a
/// press beside a release, patched on grid boards of 100 and of 1,000
/// keys, do the same layering work (footprints, offsets, entries walked
/// and group visits); a cut's visits grow with the board, a patch's do
/// not. Moving the groups is the patch's one walk that follows the board:
/// a press alone moves every group after the key's (the tail), and a press
/// beside a release moves only the groups between (their shifts cancel),
/// the same on either board.
#[test]
fn a_press_does_the_same_work_on_a_board_ten_times_larger() {
    let small = press_work(100);
    let large = press_work(1_000);
    let works = |frames: &[(Work, u32)]| frames.iter().map(|&(work, _)| work).collect::<Vec<_>>();
    assert_eq!(works(&small), works(&large));
    assert!(
        large
            .iter()
            .all(|&((_, _, _, visits), _)| (2..=40).contains(&visits)),
        "{large:?}"
    );
    // A press or a release alone: the tail moves, grown with the board.
    for at in [0, 2, 3] {
        assert!(
            small[at].1 >= 60 && large[at].1 >= 10 * small[at].1 - 40,
            "{small:?} {large:?}"
        );
    }
    // A press beside a release: the shifts cancel past the second.
    for at in [1, 4] {
        assert_eq!(small[at].1, large[at].1, "{small:?} {large:?}");
        assert!(small[at].1 <= 8, "{small:?}");
    }
}

/// F-771 step 4a, the row index and the chain across a patched cut: a key
/// moved (its row's entry changed: the chain is built), key 10 pressed (a
/// group more: every later group moves an index), key 50 moved (the chain
/// must reach its group at its new index), then key 10's chassis moved and
/// key 10's own row moved (their entries: the chain), and last the
/// chassis row scaled, then key 10's row (dirty rows: the row index must
/// hold the label the press moved onto the chassis row, and not on key
/// 10's row). Each frame after the press does the work a window that only
/// cuts does, and every layer and pixel is a fresh window's.
#[test]
fn a_patched_cut_keeps_the_row_index_and_the_chain() {
    let shared = common::shared();
    let mut board = Board::grid(100);
    board.plates = false;
    board.up.fill(true);
    let mut trio = Trio::new(&shared, board.config());
    trio.step(&shared, &board.full(), true, "the full frame");
    let mut delta = FrameDelta::new();
    let (key, chassis) = (Board::key_row(10), Board::key_row(10) + 1);
    for frame in 0..8 {
        delta.reset();
        match frame {
            0 | 2 => {
                board.at[50][1] += 1.5;
                board.write_key_rows(&mut delta, 50);
            }
            1 => board.press(&mut delta, 10),
            3 | 5 => {
                board.chassis[10][0] += 1.0;
                board.write_key_rows(&mut delta, 10);
            }
            4 => {
                board.at[10][0] += 1.0;
                board.write_key_rows(&mut delta, 10);
            }
            6 => {
                let [x, y] = board.chassis[10];
                let scaled = [[1.25, 0.0], [0.0, 1.25], [x, y]];
                let local = RowLocal::new(row(key), RowKind::Affine).with_affine(scaled);
                Board::write_row(&mut delta, chassis, local);
            }
            _ => {
                let [x, y] = board.at[10];
                let scaled = [[1.5, 0.0], [0.0, 1.5], [x, y]];
                let local = RowLocal::new(row(1), RowKind::Affine).with_affine(scaled);
                Board::write_row(&mut delta, key, local);
            }
        }
        let what = format!("frame {frame}");
        let [report, cut] = trio.step(&shared, &delta, true, &what);
        if frame == 1 {
            assert!(report.cut_patched, "{what}: {:?}", report.cut_fallback);
            assert!(report.groups_moved >= 80, "{what}: {report:?}");
        } else {
            assert!(report.footprint_writes > 0, "{what}: nothing layered");
            assert_eq!(quiet_work(&report), quiet_work(&cut), "{what}");
        }
    }
}

/// F-771 step 4a: a structural frame the patch does not take cuts again,
/// counted by why, and layers as from scratch: a reset; a regroup (a key's
/// row made an opacity row); a window whose run count changed (a rim
/// added); a sort (an order key); a run in a group open across the window
/// (a plate on the content row), or a window whose top groups changed (a
/// label onto the next key's row); a key after a hair (it opens the
/// content's group again); an effect in the window (a barrier); more than
/// 16 windows; windows holding more than an eighth of the painter list; a
/// press beside keys reshaped in place, whose vacated footprints pass a
/// quarter of the entries; and presses past the headroom a cut reserved
/// (each press a group more), at the press the cut's room allows, after
/// which the cut reserves again and presses patch.
#[test]
fn cuts_that_cannot_patch_fall_back_counted_by_reason() {
    use kui_render::CutFallback as Why;
    let shared = common::shared();
    let fresh = |plates: bool, keys: usize| {
        let mut board = Board::grid(keys);
        board.plates = plates;
        board.up.fill(true);
        board
    };
    /// A reason, and the edit that should fall back for it.
    type Case<'a> = (Why, &'a dyn Fn(&mut Board, &mut FrameDelta));
    // A key's runs with plates off: its plate and face on its row are one
    // run, its label another, its rim a third, an effect after its records
    // a fourth (a barrier).
    let runs = |board: &Board, index: usize| {
        2 + usize::from(board.rim[index]) + usize::from(board.fx[index] == 2)
    };
    let cases: [Case<'_>; 12] = [
        (Why::Reset, &|board, delta| *delta = board.full()),
        (Why::Regroup, &|board, delta| {
            board.flat[20] = true;
            board.write_key_rows(delta, 20);
            board.press(delta, 30);
        }),
        (Why::Count, &|board, delta| {
            board.rim[20] = !board.rim[20];
            board.write_key(delta, 20);
        }),
        (Why::Walked, &|board, delta| {
            board.order[20] = 2 * 60 + 2;
            board.press(delta, 20);
        }),
        (Why::Ancestor, &|board, delta| {
            board.plates = true;
            *delta = board.full();
        }),
        (Why::Ancestor, &|board, delta| {
            // Its label onto the next key's row, its rim still on its own
            // (as many runs): the key's window opens three groups in the
            // content's group where it held one.
            assert!(board.rim[21] && !board.low[21]);
            board.tail[21] = true;
            board.write_key(delta, 21);
        }),
        (Why::Straddle, &|board, delta| {
            // Its label on the next key's row in the last cut: the group
            // its window opened there held the next key's runs too.
            board.tail[20] = false;
            board.press(delta, 20);
        }),
        (Why::Opener, &|board, delta| board.press(delta, 41)),
        (Why::Barrier, &|board, delta| board.press(delta, 60)),
        (Why::Windows, &|board, delta| {
            for index in 0..17 {
                board.press(delta, 2 * index + 1);
            }
        }),
        (Why::Bound, &|board, delta| {
            // Sixteen keys with rims (three runs each, where a key without
            // has two): 48 runs, over an eighth of the list's (some 330).
            let len = (0..board.keys)
                .map(|index| runs(board, index))
                .sum::<usize>()
                + HAIRS;
            let held: usize = (1..=16).map(|index| runs(board, 3 * index)).sum();
            assert!(held * 8 > len, "{held} of {len}");
            for index in 1..=16 {
                assert!(board.rim[3 * index]);
                board.press(delta, 3 * index);
            }
        }),
        (Why::Vacated, &|board, delta| {
            // Fifty keys reshaped in place (all their runs vacate their
            // footprints): with the press's, past a quarter of the entries.
            board.press(delta, 30);
            for index in (0..50).filter(|&index| index != 30) {
                board.face[index] = [12.0, 8.0];
                board.write_key(delta, index);
            }
        }),
    ];
    for (why, edit) in cases {
        // The store splices at most an eighth of the segments' windows and
        // walks past it: 17 windows need 136 segments.
        let keys = if matches!(why, Why::Windows | Why::Bound) {
            140
        } else {
            100
        };
        let mut board = fresh(false, keys);
        board.fx[60] = 2;
        board.tail[20] = why == Why::Straddle;
        let mut trio = Trio::new(&shared, board.config());
        trio.step(&shared, &board.full(), false, "the full frame");
        let mut delta = FrameDelta::new();
        edit(&mut board, &mut delta);
        let what = format!("{why:?}");
        let [report, _] = trio.step(&shared, &delta, true, &what);
        if why == Why::Ancestor && board.plates {
            // The plates' full frame cut; their press falls back.
            delta.reset();
            board.press(&mut delta, 20);
            let [report, _] = trio.step(&shared, &delta, true, &what);
            assert_eq!(report.cut_fallback, Some(why), "{what}");
        } else {
            assert_eq!(report.cut_fallback, Some(why), "{what}");
        }
        assert!(!report.cut_patched, "{what}");
        assert_eq!(
            trio.patching.counters().encode.cut_fallbacks.get(why),
            1 + u64::from(why == Why::Reset),
            "{what}"
        );
    }
    // Each press a group more, never let go: the headroom runs out, the
    // cut reserves again, and the presses patch after it.
    let mut board = fresh(false, 100);
    let mut trio = Trio::new(&shared, board.config());
    trio.step(&shared, &board.full(), false, "the full frame");
    // The full frame's groups: the cut's room is an eighth more and 64.
    let groups = trio.patching.groups_rebased() as usize;
    assert!(groups > board.keys, "{groups} groups");
    let mut delta = FrameDelta::new();
    let mut seen = Vec::new();
    for index in 0..board.keys {
        // Key 0 opens the root's group, and a key after a hair the
        // content's: both fall back.
        if [0, 41, 56, 71, 86].contains(&index) {
            continue;
        }
        delta.reset();
        board.press(&mut delta, index);
        let what = format!("press {index}");
        let [report, _] = trio.step(&shared, &delta, index % 10 == 0, &what);
        seen.push(report.cut_fallback);
    }
    let capacity = seen.iter().position(|why| *why == Some(Why::Capacity));
    let at = capacity.unwrap_or_else(|| panic!("no capacity fallback: {seen:?}"));
    // Each patched press a group more: the first past the room falls back.
    assert_eq!(at, groups / 8 + 64, "{groups} groups: {seen:?}");
    assert!(seen.len() >= at + 6, "five presses after it: {seen:?}");
    assert!(seen[..at].iter().all(Option::is_none), "{seen:?}");
    assert!(seen[at + 1..].iter().all(Option::is_none), "{seen:?}");
}

/// F-771 step 4a, the departures: a key of many entries (24 small quads
/// after its label) presses, its label going onto its chassis row, set
/// far off the label's place, and lets go. On the release the chassis's
/// group, carried nowhere, departs: its footprint is vacated in the key's
/// container (a positive control only: no offset there turns on it, so a
/// departure dropped passes here;
/// [`a_window_group_carried_nowhere_vacates_its_footprint`] pins the
/// value). A key's edits around it (a move of the chassis while pressed, a
/// second press) keep the layers too, every frame patched.
#[test]
fn a_release_vacates_its_chassis_group_where_it_stood() {
    let shared = common::shared();
    let mut board = Board::grid(100);
    board.plates = false;
    board.up.fill(true);
    board.fat[30] = true;
    board.chassis[30] = [10.0, 8.0];
    let mut trio = Trio::new(&shared, board.config());
    trio.step(&shared, &board.full(), true, "the full frame");
    let mut delta = FrameDelta::new();
    for frame in 0..5 {
        delta.reset();
        match frame {
            1 => {
                board.chassis[30] = [3.0, 9.0];
                board.write_key_rows(&mut delta, 30);
            }
            _ => board.press(&mut delta, 30),
        }
        let what = format!("frame {frame}");
        let [report, _] = trio.step(&shared, &delta, true, &what);
        assert_eq!(
            report.cut_patched,
            frame != 1,
            "{what}: {:?}",
            report.cut_fallback
        );
        if report.cut_patched {
            assert!(
                report.entries_carried >= 1,
                "{what}: the key's group carried"
            );
            assert!(report.layer_writes > 0, "{what}: layered");
        }
        if frame == 2 || frame == 4 {
            assert!(
                trio.patching.window_groups_departed() >= 1,
                "{what}: the chassis's group did not depart"
            );
        }
    }
}

/// F-771 step 4a (council round 2), a window group carried nowhere
/// vacates its footprint in its parent: the only way the patch reaches
/// what was over it there when the parent is carried and visited by its
/// marked pass. In `P` of a [`Carry`] scene, one segment `W` opens `A`, a
/// transform in `P`, holding only child groups: `C`, a quad on row 3; `D`,
/// a line on row 4 over `C`'s quad (another kind, so its offset in `A` is
/// `C`'s plus one); and eight small quads apart, each on a row of its own,
/// so a seed and a vacated footprint stay under a quarter of `A`'s ten
/// entries; sixty more small quads in `P`, apart from `A`, keep the
/// footprints the patch checks under a quarter of the entries (a smaller
/// scene falls back as `Vacated`). `C`'s quad moves onto `A`'s own row, far
/// from `D`: `C` goes, carried nowhere, and `A` keeps its key, so the patch
/// carries it and visits it by its marked pass. `D`'s runs did not change
/// and the quad's new place is not under it, so only `C`'s footprint,
/// vacated in `A`, marks `D` again, and it drops to offset 0 (a departure
/// dropped leaves it at 1). Then the quad goes back into `C`, and `D` rises
/// again. Every frame patches, and every layer and pixel is a fresh
/// window's. (Its top group cannot go: a patch keeps the top groups one for
/// one.)
#[test]
fn a_window_group_carried_nowhere_vacates_its_footprint() {
    let shared = common::shared();
    let mut rows = vec![
        RowLocal::new(row(1), RowKind::Affine).with_translation(60.0, 25.0),
        carry_affine(2, 0.0),
        carry_affine(2, 0.0),
    ];
    rows.extend((0..8).map(|_| carry_affine(2, 0.0)));
    let segment = |on: u32, rect: [f32; 4]| {
        let mut stretches = vec![
            carry_quad(rect, 100, on),
            carry_line([0.0, 5.0], [20.0, 5.0], 150, 4),
        ];
        stretches.extend((0..8u8).map(|at| {
            let x = f32::from(at) * 5.0;
            carry_quad([x, 15.0, x + 3.0, 18.0], 60 + at * 10, 5 + u32::from(at))
        }));
        carry_piece(10, 50, stretches)
    };
    let mut pieces = vec![segment(3, [0.0, 0.0, 20.0, 10.0])];
    pieces.extend((0..60u32).map(|at| {
        let (x, y) = ((at % 10) as f32 * 5.0, 25.0 + (at / 10) as f32 * 5.0);
        let quad = carry_quad([x, y, x + 3.0, y + 3.0], 30 + (at % 40) as u8, 1);
        carry_piece(200 + at, 1000 + u64::from(at), vec![quad])
    }));
    let scene = Carry::of(&rows, pieces);
    let mut trio = Trio::new(&shared, config());
    trio.step(&shared, &scene.full(), true, "the full frame");
    let mut delta = FrameDelta::new();
    for (on, rect, what) in [
        (2, [30.0, 0.0, 40.0, 10.0], "C's quad onto A's row, far off"),
        (3, [0.0, 0.0, 20.0, 10.0], "C's quad back under D"),
    ] {
        delta.reset();
        Carry::write(&mut delta, &segment(on, rect));
        let [report, _] = trio.step(&shared, &delta, true, what);
        assert!(report.cut_patched, "{what}: {:?}", report.cut_fallback);
        assert!(
            trio.patching.window_groups_departed() >= u32::from(on == 2),
            "{what}: C did not depart"
        );
    }
}

/// F-771 step 4a, patches across an effect (a barrier after key 60's
/// records: the keys after it are a second epoch): key 30 pressed alone
/// (every later group moves an index, the second epoch's root with them),
/// key 31 pressed as key 30 is let go, key 70 pressed (its window's groups
/// open in the second epoch), key 70's chassis moved (no structural
/// change: its label, pressed onto its chassis row, set over key 60's rim,
/// is drawn in a damaged rect after the barrier, over the rim, only in its
/// epoch), key 31 let go (the root moves back), key 70 let go. Every
/// structural frame patches, and every layer, epoch and pixel, of the
/// window drawn whole and of the one drawn in its damaged rects (which
/// reads each epoch's root and each entry's epoch), is a fresh window's.
#[test]
fn a_patched_cut_moves_the_epochs_roots_and_opens_groups_in_their_epoch() {
    let shared = common::shared();
    let mut board = Board::grid(100);
    board.plates = false;
    board.up.fill(true);
    board.fx[60] = 2;
    // Key 70 sits a row of keys below key 60: its chassis 14 units up.
    board.chassis[70] = [0.0, -14.0];
    let mut trio = Trio::new(&shared, board.config());
    trio.step(&shared, &board.full(), true, "the full frame");
    let mut delta = FrameDelta::new();
    for (frame, pressed) in [&[30][..], &[31, 30], &[70], &[], &[31], &[70]]
        .into_iter()
        .enumerate()
    {
        delta.reset();
        if pressed.is_empty() {
            board.chassis[70][0] += 1.0;
            board.write_key_rows(&mut delta, 70);
        }
        for &index in pressed {
            board.press(&mut delta, index);
        }
        let what = format!("frame {frame}: {pressed:?}");
        let [report, cut] = trio.step(&shared, &delta, true, &what);
        if pressed.is_empty() {
            assert!(report.footprint_writes > 0, "{what}: nothing layered");
            assert_eq!(quiet_work(&report), quiet_work(&cut), "{what}");
        } else {
            assert!(report.cut_patched, "{what}: {:?}", report.cut_fallback);
        }
    }
}

/// F-771 step 4a (council round 2), a top window group kept whole keeps
/// its base by the carry alone: nothing rebases it. In `P` of a [`Carry`]
/// scene, one segment `W` opens three top groups (their parent `P`'s
/// group, outside the window): `A`, a line on row 2; `B`, a line on row 3,
/// apart from everything; and `A'`, row 2 again, holding only the child
/// `C` on row 4 (a quad over `A`'s line, of another kind, so `A'`'s offset
/// in `P`, and its base, is above `A`'s: a quad over a quad would share its
/// layer; and a short line inside the quad). `W`'s line moves into
/// row 5, a transform in row 3: `B` gains a child, and the patch keeps
/// `A` and `A'` whole, `A'` with a base and a child (the positive control).
/// Then `C`'s line shortens inside its quad, as no structural change: `C`
/// is layered again and rebased from `A'`'s base, and its footprint and
/// profile stay, so nothing above it is. A base the carry dropped reads 0
/// there. Every layer, epoch and pixel is a fresh window's, and the frame
/// does a cut's work.
#[test]
fn a_top_window_group_kept_whole_keeps_its_base() {
    let shared = common::shared();
    let rows = [
        RowLocal::new(row(1), RowKind::Affine).with_translation(0.0, 25.0),
        RowLocal::new(row(1), RowKind::Affine).with_translation(40.0, 25.0),
        carry_affine(2, 0.0),
        carry_affine(3, 0.0),
    ];
    let segment = |line_on: u32, inner: [f32; 2]| {
        carry_piece(
            10,
            50,
            vec![
                carry_line([0.0, 5.0], [20.0, 5.0], 100, 2),
                carry_line([0.0, 5.0], [10.0, 5.0], 150, line_on),
                carry_quad([0.0, 0.0, 20.0, 10.0], 180, 4),
                carry_line([inner[0], 5.0], [inner[1], 5.0], 210, 4),
            ],
        )
    };
    let scene = Carry::of(&rows, vec![segment(3, [5.0, 15.0])]);
    let mut trio = Trio::new(&shared, config());
    trio.step(&shared, &scene.full(), true, "the full frame");
    let mut delta = FrameDelta::new();
    Carry::write(&mut delta, &segment(5, [5.0, 15.0]));
    let what = "W's line into row 5";
    let [report, _] = trio.step(&shared, &delta, true, what);
    assert!(report.cut_patched, "{what}: {:?}", report.cut_fallback);
    assert!(
        trio.patching.window_tops_kept_based() >= 1,
        "{what}: no top group kept whole with a base and a child"
    );
    delta.reset();
    Carry::write(&mut delta, &segment(5, [6.0, 14.0]));
    let what = "C's line shortened";
    let [report, cut] = trio.step(&shared, &delta, true, what);
    assert!(
        !report.cut_patched && report.cut_fallback.is_none(),
        "{what}: {report:?}"
    );
    assert!(report.footprint_writes > 0, "{what}: nothing layered");
    assert_eq!(quiet_work(&report), quiet_work(&cut), "{what}");
}

/// F-771 step 4a, a window group kept whole as a cut keeps one: key 30 is
/// fat (24 quads on its own row after its label) with its rim low (on its
/// chassis row, after the quads). Pressed, its label opens a chassis group
/// before the quads, and the rim's chassis group after them keeps its key,
/// runs and entries, so the patch keeps it whole (its tree, offsets and
/// base carried from the stash); let go, the label's group goes and the
/// rim's is kept again. Every frame patches with the group kept, and every
/// layer and pixel is a fresh window's.
#[test]
fn a_window_group_whose_runs_did_not_change_is_kept_whole() {
    let shared = common::shared();
    let mut board = Board::grid(100);
    board.plates = false;
    board.up.fill(true);
    board.fat[30] = true;
    board.low[30] = true;
    assert!(board.rim[30], "key 30 has a rim");
    let mut trio = Trio::new(&shared, board.config());
    trio.step(&shared, &board.full(), true, "the full frame");
    let mut delta = FrameDelta::new();
    for frame in 0..4 {
        delta.reset();
        board.press(&mut delta, 30);
        let what = format!("frame {frame}");
        let [report, _] = trio.step(&shared, &delta, true, &what);
        assert!(report.cut_patched, "{what}: {:?}", report.cut_fallback);
        assert!(
            trio.patching.window_groups_kept() >= 1,
            "{what}: the rim's chassis group is not kept whole"
        );
    }
}

/// F-771 step 4a: presses noted over two deltas before one frame patch as
/// one (design T8: key 10 pressed in the first, key 12 in the second with
/// key 50 moved); then, around the hair after key 40 (the content's group
/// opens again after it), key 45 pressed and key 35 pressed as key 45 is
/// let go: the groups between move an index, among them the hair's group
/// and the content's second group, whose children no stretch holds; then
/// key 60 moved. Every structural frame patches, every layer and pixel is
/// a fresh window's, and the move does a cut's work.
#[test]
fn presses_over_two_deltas_and_around_a_hair_patch_as_a_cut() {
    let shared = common::shared();
    let mut board = Board::grid(100);
    board.plates = false;
    board.up.fill(true);
    let mut trio = Trio::new(&shared, board.config());
    trio.step(&shared, &board.full(), true, "the full frame");
    let (mut first, mut second) = (FrameDelta::new(), FrameDelta::new());
    board.press(&mut first, 10);
    board.press(&mut second, 12);
    board.at[50][1] += 1.5;
    board.write_key_rows(&mut second, 50);
    let [report, _] = trio.step_all(&shared, &[&first, &second], true, "two deltas");
    assert!(report.cut_patched, "two deltas: {:?}", report.cut_fallback);
    let mut delta = FrameDelta::new();
    for (frame, pressed) in [&[45][..], &[35, 45]].into_iter().enumerate() {
        delta.reset();
        for &index in pressed {
            board.press(&mut delta, index);
        }
        let what = format!("frame {frame}: {pressed:?}");
        let [report, _] = trio.step(&shared, &delta, true, &what);
        assert!(report.cut_patched, "{what}: {:?}", report.cut_fallback);
    }
    delta.reset();
    board.at[60][0] += 1.0;
    board.write_key_rows(&mut delta, 60);
    let [report, cut] = trio.step(&shared, &delta, true, "key 60 moved");
    assert!(report.footprint_writes > 0, "key 60 moved: nothing layered");
    assert_eq!(quiet_work(&report), quiet_work(&cut), "key 60 moved");
}

/// F-771 step 4a, design T9: a compaction of the run table renumbers every
/// run, which the store notes as a walk of its painter list, so that frame
/// cuts again (Walked) whatever else it holds; the press after it patches.
/// Keys 50 to 61 gain or drop their rims every frame (a count change, so
/// fresh runs in the table, falling back as Count) beside a press of key
/// 10, on a table of 1,024 runs, until the table compacts.
#[test]
fn a_compaction_walks_the_list_and_its_frame_cuts_again() {
    use kui_render::CutFallback as Why;
    let shared = common::shared();
    let mut board = Board::grid(100);
    board.plates = false;
    board.up.fill(true);
    let config = WindowConfig {
        max_runs: 1_024,
        ..board.config()
    };
    let mut trio = Trio::new(&shared, config);
    trio.step(&shared, &board.full(), true, "the full frame");
    let mut delta = FrameDelta::new();
    let mut compacted = false;
    for frame in 0..200 {
        delta.reset();
        for index in 50..62 {
            board.rim[index] = !board.rim[index];
            board.write_key(&mut delta, index);
        }
        board.press(&mut delta, 10);
        let before = trio.patching.counters().store.compactions;
        let what = format!("frame {frame}");
        let [report, _] = trio.step(&shared, &delta, frame % 10 == 0, &what);
        assert!(!report.cut_patched, "{what}: a count change patched");
        if trio.patching.counters().store.compactions > before {
            assert_eq!(report.cut_fallback, Some(Why::Walked), "{what}");
            compacted = true;
            break;
        }
        assert_eq!(report.cut_fallback, Some(Why::Count), "{what}");
    }
    assert!(compacted, "no compaction in 200 frames");
    delta.reset();
    board.press(&mut delta, 10);
    let [report, _] = trio.step(&shared, &delta, true, "the press after it");
    assert!(
        report.cut_patched,
        "the press after it: {:?}",
        report.cut_fallback
    );
}
