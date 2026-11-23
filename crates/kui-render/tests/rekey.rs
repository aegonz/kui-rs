//! Rekeys that keep the order: a respread of draw-order labels reaches the
//! window as key writes. A frame of them alone sorts nothing, lays out
//! nothing and builds no list, and every frame draws what a new window
//! fed the same scene draws, including when the rekeys break their
//! promise (a fold after moves, a move back to a key a respread crossed,
//! a newer generation written with a rekey's key, or a bad caller). Needs
//! the Metal adapter; never skipped.

mod common;

use common::{Rng, differing, root_prop, root_row};
use kui_records::{
    DeltaCapacity, DeltaFlags, FrameDelta, Layer, LineRec, Paint, PaletteEntry, QuadRec, RowIndex,
    SegmentHeader, SegmentId,
};
use kui_render::{Outcome, RetainedTarget, WindowConfig, WindowRenderer};
use kui_types::Color;

const WIDTH: u32 = 96;
const HEIGHT: u32 = 64;
const PALETTE: usize = 4;
/// The first keys' spacing: room for respreads and moves between them.
const SPACING: u64 = 1 << 12;

/// The app's side: each segment's quads and lines, key, generation and
/// liveness.
struct Scene {
    quads: Vec<Vec<QuadRec>>,
    lines: Vec<Vec<LineRec>>,
    keys: Vec<u64>,
    generations: Vec<u32>,
    live: Vec<bool>,
    palette: Vec<PaletteEntry>,
    /// A segment moved away, to come back to its old key in a later frame:
    /// its index, that key and its generation.
    away: Option<(usize, u64, u32)>,
}

impl Scene {
    /// `segments` live segments of overlapping translucent quads, keyed
    /// about [`SPACING`] apart in index order, unevenly, so a respread
    /// changes every key it spreads.
    fn new(rng: &mut Rng, segments: usize) -> Self {
        let mut scene = Self {
            quads: vec![Vec::new(); segments],
            lines: vec![Vec::new(); segments],
            keys: (0..segments as u64)
                .map(|i| (i + 1) * SPACING + 1 + rng.below(SPACING / 2))
                .collect(),
            generations: vec![0; segments],
            live: vec![true; segments],
            palette: (0..PALETTE)
                .map(|_| PaletteEntry::from_color(color(rng)))
                .collect(),
            away: None,
        };
        for index in 0..segments {
            scene.repaint(rng, index);
        }
        scene
    }

    fn id(&self, index: usize) -> SegmentId {
        SegmentId::new(index as u32, self.generations[index]).expect("small index")
    }

    fn repaint(&mut self, rng: &mut Rng, index: usize) {
        let count = 1 + rng.below(3) as usize;
        self.quads[index] = (0..count).map(|_| quad(rng)).collect();
        // A line over the quads in one segment in three: a second kind,
        // whose layer a sort may keep apart from the quads'.
        self.lines[index] = if rng.below(3) == 0 {
            vec![line(rng)]
        } else {
            Vec::new()
        };
    }

    fn write(&self, delta: &mut FrameDelta, index: usize) {
        let mut segment = delta.begin_segment(SegmentHeader {
            id: self.id(index),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: self.keys[index],
            clip_group: 0,
        });
        segment.push(&self.quads[index]);
        segment.push(&self.lines[index]);
        segment.finish();
    }

    /// Everything, as a FULL delta.
    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for index in (0..self.quads.len()).filter(|&i| self.live[i]) {
            self.write(&mut delta, index);
        }
        delta.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
        delta.write_palette(0, &self.palette).expect("palette fits");
        delta
    }

    /// The live segments in painter's order.
    fn sorted(&self) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.quads.len()).filter(|&i| self.live[i]).collect();
        order.sort_unstable_by_key(|&i| (self.keys[i], i));
        order
    }

    /// Respread `len` segments from place `from` in painter's order: new
    /// keys spread evenly between their neighbours' keys, so the order is
    /// kept. Rekeyed in `delta`; the segments whose keys changed.
    fn respread(&mut self, delta: &mut FrameDelta, from: usize, len: usize) -> Vec<usize> {
        let order = self.sorted();
        let window = &order[from.min(order.len())..(from + len).min(order.len())];
        let low = from
            .checked_sub(1)
            .and_then(|at| order.get(at))
            .map_or(0, |&i| self.keys[i]);
        let high = order
            .get(from + window.len())
            .map_or(u64::MAX >> 1, |&i| self.keys[i]);
        let step = (high - low) / (window.len() as u64 + 1);
        let mut changed = Vec::new();
        if step == 0 {
            return changed;
        }
        for (n, &index) in window.iter().enumerate() {
            let key = low + step * (n as u64 + 1);
            if key != self.keys[index] {
                self.keys[index] = key;
                delta.rekey_keeping_order(self.id(index), key);
                changed.push(index);
            }
        }
        changed
    }

    /// A key free between two neighbours in painter's order, near place
    /// `at`, if any gap is wide enough.
    fn gap_key(&self, at: usize) -> Option<u64> {
        let order = self.sorted();
        let keys: Vec<u64> = std::iter::once(0)
            .chain(order.iter().map(|&i| self.keys[i]))
            .chain(std::iter::once(u64::MAX >> 1))
            .collect();
        let at = at.min(keys.len() - 2);
        (at..keys.len() - 1)
            .chain(0..at)
            .map(|i| (keys[i], keys[i + 1]))
            .find(|(low, high)| high - low >= 2)
            .map(|(low, high)| low + (high - low) / 2)
    }

    fn key_taken(&self, key: u64) -> bool {
        (0..self.quads.len()).any(|i| self.live[i] && self.keys[i] == key)
    }

    /// One frame of random edits, applied here and recorded in `delta`.
    /// Rekeys come before the frame's writes, as paint makes them.
    fn edit(&mut self, rng: &mut Rng, delta: &mut FrameDelta) {
        let segments = self.quads.len() as u64;
        if let Some((index, old, generation)) = self.away
            && rng.below(3) == 0
        {
            self.away = None;
            if self.live[index] && self.generations[index] == generation && !self.key_taken(old) {
                self.keys[index] = old;
                delta.set_order_key(self.id(index), old);
            }
        }
        let live = self.sorted().len();
        if rng.below(2) == 0 && live > 0 {
            let from = rng.below(live as u64) as usize;
            let len = 1 + rng.below(12) as usize;
            let rekeyed = self.respread(delta, from, len);
            // A respread segment re-recorded in the same frame.
            if let Some(&index) = rekeyed.first()
                && rng.below(3) == 0
            {
                self.repaint(rng, index);
                self.write(delta, index);
            }
        }
        let index = rng.below(segments) as usize;
        match rng.below(16) {
            0 | 1 if self.live[index] => {
                self.repaint(rng, index);
                self.write(delta, index);
            }
            2 | 3 if self.live[index] => {
                // A move to a gap elsewhere.
                if let Some(key) = self.gap_key(rng.below(segments) as usize) {
                    self.keys[index] = key;
                    delta.set_order_key(self.id(index), key);
                }
            }
            4 | 5 if self.live[index] => {
                // Moved away, a respread where it was, and moved back to
                // its old key when that key is still free: one order edit
                // to the key the window holds, while rekeys may cross it.
                let old = self.keys[index];
                let at = self.sorted().iter().position(|&i| i == index).unwrap_or(0);
                self.keys[index] = u64::MAX >> 2;
                delta.set_order_key(self.id(index), self.keys[index]);
                self.respread(delta, at.saturating_sub(2), 4);
                if !self.key_taken(old) {
                    self.keys[index] = old;
                    delta.set_order_key(self.id(index), old);
                }
            }
            6 if self.live[index] => {
                // A caller that breaks the promise.
                let key = rng.below(segments + 2) * SPACING / 2 + 1;
                if !self.key_taken(key) {
                    self.keys[index] = key;
                    delta.rekey_keeping_order(self.id(index), key);
                }
            }
            7 if self.live[index] => {
                delta.remove_segment(self.id(index));
                self.live[index] = false;
                self.generations[index] += 1;
            }
            7..=9 if !self.live[index] => {
                if let Some(key) = self.gap_key(rng.below(segments) as usize) {
                    self.keys[index] = key;
                    self.live[index] = true;
                    self.repaint(rng, index);
                    self.write(delta, index);
                }
            }
            10 => {
                let slot = rng.below(PALETTE as u64) as usize;
                self.palette[slot] = PaletteEntry::from_color(color(rng));
                delta
                    .write_palette(slot as u16, &self.palette[slot..=slot])
                    .expect("fits");
            }
            11 if self.live[index] && self.away.is_none() => {
                // Moved away now, and back to its old key a few frames on:
                // respreads in between may cross that key, and the drawing
                // thread may apply both with no sort between them.
                self.away = Some((index, self.keys[index], self.generations[index]));
                self.keys[index] = (u64::MAX >> 2) + index as u64;
                delta.set_order_key(self.id(index), self.keys[index]);
            }
            _ => {}
        }
    }
}

/// A random line across a good part of the target.
fn line(rng: &mut Rng) -> LineRec {
    let point = |rng: &mut Rng| [rng.unit() * WIDTH as f32, rng.unit() * HEIGHT as f32];
    LineRec::new(
        point(rng),
        point(rng),
        2.0 + rng.unit() * 6.0,
        Paint::Literal(color(rng)),
        RowIndex::ZERO,
    )
}

fn color(rng: &mut Rng) -> Color {
    let channel = |rng: &mut Rng| rng.below(256) as u8;
    let alpha = [255, 160, 96][rng.below(3) as usize];
    Color::rgba(channel(rng), channel(rng), channel(rng), alpha)
}

/// A random quad over a good part of the target: segments overlap, so
/// painter's order shows in the pixels.
fn quad(rng: &mut Rng) -> QuadRec {
    let x = rng.unit() * WIDTH as f32 - 12.0;
    let y = rng.unit() * HEIGHT as f32 - 12.0;
    let rect = [
        x,
        y,
        x + 12.0 + rng.unit() * 40.0,
        y + 10.0 + rng.unit() * 30.0,
    ];
    let fill = if rng.below(2) == 0 {
        Paint::Literal(color(rng))
    } else {
        Paint::slot(rng.below(PALETTE as u64) as u16)
    };
    QuadRec::new(rect, fill, RowIndex::ZERO)
}

fn config() -> WindowConfig {
    common::small_config()
}

fn new_window() -> (WindowRenderer, RetainedTarget) {
    let shared = common::shared();
    (
        WindowRenderer::new(&shared, config()),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
    )
}

/// The pixels a new window draws for the scene.
fn fresh(scene: &Scene) -> Vec<u8> {
    let (mut window, target) = new_window();
    window.apply(&scene.full());
    window.render_full(&target);
    target.read_pixels(&common::shared())
}

/// A frame of rekeys that keep the order, alone: no sort, no walk of the
/// painter list, no footprint, no layer, no list, and the pixels a new
/// window draws. The same keys as order edits (the positive control)
/// sort and lay those segments out again.
#[test]
fn a_respread_frame_sorts_lays_out_and_builds_nothing() {
    let shared = common::shared();
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut scene = Scene::new(&mut rng, 24);
    let (mut window, target) = new_window();
    window.apply(&scene.full());
    let first = window.render_full(&target);
    assert!(first.lists_built && first.footprint_writes > 0 && first.layer_writes > 0);
    window.render_full(&target);
    let before = window.counters().store;

    let mut delta = FrameDelta::new();
    let rekeyed = scene.respread(&mut delta, 6, 10);
    assert_eq!(rekeyed.len(), 10, "every key of the window changed");
    assert_eq!((delta.rekeys().len(), delta.order_edits().len()), (10, 0));
    window.apply(&delta);
    let report = window.render_full(&target);
    let store = window.counters().store;
    assert_eq!(
        (store.sorts, store.rebuilds),
        (before.sorts, before.rebuilds),
        "a respread sorts nothing and walks nothing"
    );
    assert_eq!(
        (store.rekeys - before.rekeys, store.rekey_fallbacks),
        (10, 0)
    );
    assert_eq!(
        (report.footprint_writes, report.layer_writes),
        (0, 0),
        "a respread lays nothing out: {report:?}"
    );
    assert!(
        !report.lists_built && report.order_bytes == 0,
        "a respread builds no list: {report:?}"
    );
    assert_eq!(
        differing(&target.read_pixels(&shared), &fresh(&scene)),
        0,
        "the window draws what a new one does"
    );

    // Rendered with damage, a respread changes no pixel: the frame is the
    // composite it was, and nothing is drawn or submitted. (The first
    // damage frame after full ones draws whole, as it has no picture yet.)
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    while !window.poll_completion() {
        std::thread::yield_now();
    }
    let frames = window.counters().frames;
    let before = window.counters().store;
    let mut delta = FrameDelta::new();
    let rekeyed = scene.respread(&mut delta, 4, 8);
    assert!(!rekeyed.is_empty());
    window.apply(&delta);
    let report = window.render(&target);
    let store = window.counters().store;
    assert_eq!(
        (store.rekeys - before.rekeys, store.rekey_fallbacks),
        (rekeyed.len() as u64, before.rekey_fallbacks),
        "the store wrote every key, with no fallback"
    );
    assert_eq!(report.outcome, Outcome::IdenticalComposite, "{report:?}");
    assert_eq!((report.frame, report.draws), (0, 0));
    assert_eq!(window.counters().frames, frames, "no frame submitted");
    assert_eq!(differing(&target.read_pixels(&shared), &fresh(&scene)), 0);
    // The positive control, with damage: one segment moved past the next
    // by an order edit draws.
    let order = scene.sorted();
    let (moved, next) = (order[2], order[3]);
    scene.keys[moved] = scene.keys[next] + 1;
    let mut delta = FrameDelta::new();
    delta.set_order_key(scene.id(moved), scene.keys[moved]);
    window.apply(&delta);
    let report = window.render(&target);
    assert_ne!(report.outcome, Outcome::IdenticalComposite, "{report:?}");
    assert!(report.draws > 0 && window.counters().frames == frames + 1);
    assert_eq!(differing(&target.read_pixels(&shared), &fresh(&scene)), 0);

    // A respread whose first segment is re-recorded in the same frame,
    // after its rekey and with the same runs: a rewrite in place, still
    // no sort. The window applies rekeys before writes for this.
    let before = window.counters().store;
    let mut delta = FrameDelta::new();
    let rekeyed = scene.respread(&mut delta, 2, 3);
    assert!(!rekeyed.is_empty());
    scene.write(&mut delta, rekeyed[0]);
    window.apply(&delta);
    let report = window.render_full(&target);
    let store = window.counters().store;
    assert_eq!(
        (store.sorts, store.rebuilds, store.rekey_fallbacks),
        (before.sorts, before.rebuilds, 0),
        "a rekeyed segment re-recorded with its key is no move"
    );
    assert_eq!((report.footprint_writes, report.layer_writes), (0, 0));
    assert_eq!(differing(&target.read_pixels(&shared), &fresh(&scene)), 0);

    // The positive control: the same kind of keys as order edits.
    let before = window.counters().store;
    let mut delta = FrameDelta::new();
    let order = scene.sorted();
    for (n, &index) in order[6..16].iter().enumerate() {
        scene.keys[index] += 1 + n as u64;
        delta.set_order_key(scene.id(index), scene.keys[index]);
    }
    window.apply(&delta);
    let report = window.render_full(&target);
    let store = window.counters().store;
    assert_eq!(store.sorts, before.sorts + 1, "an order edit sorts");
    assert!(
        report.footprint_writes > 0 && report.layer_writes > 0 && report.lists_built,
        "an order edit lays out again: {report:?}"
    );
    assert_eq!(differing(&target.read_pixels(&shared), &fresh(&scene)), 0);
}

/// Rekeys that break the order draw as the moves they are: one past its
/// neighbours, two that cross an unmoved segment together, and a respread
/// over the key a moved segment comes back to in the same delta.
#[test]
fn rekeys_that_break_the_order_draw_as_moves() {
    let shared = common::shared();
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut scene = Scene::new(&mut rng, 8);
    scene.keys = (1..=8).map(|i| i * SPACING).collect();
    // Every segment one large quad over the whole target, of its own
    // translucent colour: the pixels show the whole order.
    for index in 0..8 {
        let rgb = (
            32 * index as u8,
            255 - 32 * index as u8,
            64 + 16 * index as u8,
        );
        scene.lines[index].clear();
        scene.quads[index] = vec![QuadRec::new(
            [
                4.0 + index as f32,
                2.0,
                WIDTH as f32 - 4.0,
                HEIGHT as f32 - 2.0,
            ],
            Paint::Literal(Color::rgba(rgb.0, rgb.1, rgb.2, 128)),
            RowIndex::ZERO,
        )];
    }
    let (mut window, target) = new_window();
    window.apply(&scene.full());
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    // Drawn with damage: a fallback's moves note where their runs drew.
    let check = |window: &mut WindowRenderer, scene: &Scene, what: &str| {
        let report = window.render(&target);
        assert_ne!(
            report.outcome,
            Outcome::IdenticalComposite,
            "{what}: {report:?}"
        );
        assert_eq!(
            differing(&target.read_pixels(&shared), &fresh(scene)),
            0,
            "{what}: the window draws what a new one does"
        );
    };
    let rekey = |scene: &mut Scene, delta: &mut FrameDelta, index: usize, key: u64| {
        scene.keys[index] = key;
        delta.rekey_keeping_order(scene.id(index), key);
    };

    // Segment 0 past segments 1 and 2.
    let mut delta = FrameDelta::new();
    rekey(&mut scene, &mut delta, 0, 3 * SPACING + 1);
    window.apply(&delta);
    assert_eq!(window.counters().store.rekey_fallbacks, 1);
    check(&mut window, &scene, "one past its neighbours");

    // Segments 4 and 5 together past unmoved segment 6: the pair out of
    // order is (5, 6), and 4 crossed 6 as well.
    let mut delta = FrameDelta::new();
    rekey(&mut scene, &mut delta, 4, 7 * SPACING + 10);
    rekey(&mut scene, &mut delta, 5, 7 * SPACING + 20);
    window.apply(&delta);
    assert_eq!(window.counters().store.rekey_fallbacks, 2);
    check(&mut window, &scene, "two past an unmoved one");

    // Segment 6, now just before segment 4, moves away and back to its
    // own key in one delta, while a respread carries segment 4 from after
    // it to before it. The store sees an edit to the key it holds.
    assert_eq!(&scene.sorted()[4..7], [6, 4, 5]);
    let old = scene.keys[6];
    let mut delta = FrameDelta::new();
    delta.set_order_key(scene.id(6), u64::MAX >> 2);
    rekey(&mut scene, &mut delta, 4, old - 1);
    delta.set_order_key(scene.id(6), old);
    assert_eq!(delta.order_edits().len(), 1, "one edit, to the old key");
    window.apply(&delta);
    assert_eq!(window.counters().store.rekey_fallbacks, 3);
    check(&mut window, &scene, "a move back over a respread");
}

/// Two applies with no render between them, so no sort. The first moves
/// segment 1 away and respreads segment 2 (a line) across its old key,
/// which keeps the order. The second moves segment 1 back to that key and
/// rekeys segment 0 (a quad the line overlaps) past segment 2. Segment 1's
/// entry matches its key again, but segment 2 crossed it, so it stays
/// skipped until a sort and the second rekey falls back. A sort keeps a
/// layering group's cached layers unless the group's first entry changes:
/// here segment 3 opens the group and a quad and a line swap, so a missed
/// fallback draws them in the old order.
#[test]
fn a_move_back_between_two_applies_is_checked_as_moved() {
    let shared = common::shared();
    let mut rng = Rng(0x1405_7b7e_f767_814f);
    let mut scene = Scene::new(&mut rng, 28);
    scene.keys = (1..=28).map(|i| i * SPACING).collect();
    scene.keys[3] = 1;
    let fill = |r, g, b| Paint::Literal(Color::rgba(r, g, b, 200));
    for index in 0..28 {
        scene.lines[index].clear();
        let x = 2.0 + 1.8 * index.saturating_sub(4) as f32;
        let rect = match index {
            0 => [4.0, 4.0, 48.0, 32.0],
            1 => [56.0, 40.0, 92.0, 60.0],
            3 => [60.0, 2.0, 62.0, 4.0],
            _ => [x, 34.0, x + 1.0, 36.0],
        };
        scene.quads[index] = vec![QuadRec::new(rect, fill(200, 200, 0), RowIndex::ZERO)];
    }
    scene.quads[0][0] = scene.quads[0][0].with_fill(fill(220, 40, 40));
    scene.quads[2].clear();
    scene.lines[2] = vec![LineRec::new(
        [6.0, 18.0],
        [46.0, 18.0],
        12.0,
        fill(40, 40, 220),
        RowIndex::ZERO,
    )];
    let (mut window, target) = new_window();
    window.apply(&scene.full());
    window.render_full(&target);

    let mut delta = FrameDelta::new();
    scene.keys[1] = u64::MAX >> 2;
    delta.set_order_key(scene.id(1), scene.keys[1]);
    scene.keys[2] = SPACING + 10;
    delta.rekey_keeping_order(scene.id(2), scene.keys[2]);
    window.apply(&delta);
    assert_eq!(
        window.counters().store.rekey_fallbacks,
        0,
        "a respread across a key moved away keeps the order"
    );
    let mut delta = FrameDelta::new();
    scene.keys[1] = 2 * SPACING;
    delta.set_order_key(scene.id(1), scene.keys[1]);
    scene.keys[0] = SPACING + 20;
    delta.rekey_keeping_order(scene.id(0), scene.keys[0]);
    window.apply(&delta);
    window.render_full(&target);
    assert_eq!(
        differing(&target.read_pixels(&shared), &fresh(&scene)),
        0,
        "segment 0 draws over segment 2"
    );
    assert_eq!(window.counters().store.rekey_fallbacks, 1);
}

/// A rekey of segment 0 past two neighbours, then a write of index 0 as a
/// newer generation with that key and no removal: the write places no
/// move, and the check finds the rekey at its index though its generation
/// is gone. The segments are large overlapping quads.
#[test]
fn a_rekey_then_a_newer_generation_with_its_key_draws_as_a_move() {
    let shared = common::shared();
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut scene = Scene::new(&mut rng, 8);
    scene.keys = (1..=8).map(|i| i * SPACING).collect();
    for index in 0..8 {
        scene.lines[index].clear();
        scene.quads[index] = vec![QuadRec::new(
            [
                4.0 + index as f32,
                2.0,
                WIDTH as f32 - 4.0,
                HEIGHT as f32 - 2.0,
            ],
            Paint::Literal(Color::rgba(
                32 * index as u8,
                255 - 32 * index as u8,
                64,
                128,
            )),
            RowIndex::ZERO,
        )];
    }
    let (mut window, target) = new_window();
    window.apply(&scene.full());
    window.render_full(&target);
    let mut delta = FrameDelta::new();
    scene.keys[0] = 3 * SPACING + 1;
    delta.rekey_keeping_order(scene.id(0), scene.keys[0]);
    scene.generations[0] += 1;
    scene.write(&mut delta, 0);
    assert_eq!((delta.rekeys().len(), delta.segments().len()), (1, 1));
    window.apply(&delta);
    window.render_full(&target);
    assert_eq!(
        differing(&target.read_pixels(&shared), &fresh(&scene)),
        0,
        "segment 0 draws after segments 1 and 2"
    );
    assert_eq!(window.counters().store.rekey_fallbacks, 1);
}

/// A list scrolled one segment a frame: the first segment in painter's
/// order is removed and a new one written past the last, and every third
/// frame the first eight segments are respread from key 0, across the
/// removed segment's old key, as the draw-order labels respread after a
/// removal at the top. Removals do not count against the rekeys: no frame
/// falls back, and every frame draws what a new window draws.
#[test]
fn a_scrolled_list_respreads_with_key_writes_only() {
    let shared = common::shared();
    let mut rng = Rng(0x0bad_5eed_1234_5678);
    let mut scene = Scene::new(&mut rng, 40);
    let (mut window, target) = new_window();
    let (mut reference, reference_target) = new_window();
    window.apply(&scene.full());
    let mut respreads = 0;
    for frame in 1..=300u32 {
        let mut delta = FrameDelta::new();
        let order = scene.sorted();
        let (top, last) = (order[0], order[order.len() - 1]);
        if frame % 3 == 0 {
            // The labels respread first, over the keys the top row had.
            scene.live[top] = false;
            let rekeyed = scene.respread(&mut delta, 0, 8);
            scene.live[top] = true;
            respreads += u32::from(!rekeyed.is_empty());
        }
        delta.remove_segment(scene.id(top));
        scene.generations[top] += 1;
        scene.keys[top] = scene.keys[last] + SPACING;
        scene.repaint(&mut rng, top);
        scene.write(&mut delta, top);
        window.apply(&delta);
        window.render_full(&target);
        reference.apply(&scene.full());
        reference.render_full(&reference_target);
        let differ = differing(
            &target.read_pixels(&shared),
            &reference_target.read_pixels(&shared),
        );
        assert_eq!(differ, 0, "frame {frame}: {differ} pixels differ");
    }
    let store = window.counters().store;
    eprintln!(
        "scroll: 300 frames, {respreads} respreads, {} keys written, {} fallbacks, {} sorts",
        store.rekeys, store.rekey_fallbacks, store.sorts
    );
    assert_eq!(respreads, 100);
    assert!(store.rekeys >= 700, "the respreads wrote keys: {store:?}");
    assert_eq!(
        store.rekey_fallbacks, 0,
        "no respread crossed an unmoved segment"
    );
}

/// Two thousand frames of random respreads, moves, moves back over
/// respreads, bad rekeys, rewrites, removals and remounts, some frames
/// folded together before they apply, now and then a FULL delta, and one
/// frame in three applied with no render (no sort runs between its apply
/// and the next): every rendered frame draws what a new window draws.
/// Both the key-write path and the fallback run, and the key-write path
/// takes most frames with rekeys.
#[test]
fn random_rekeys_draw_what_a_new_window_draws() {
    const FRAMES: u32 = 2000;
    let shared = common::shared();
    let mut rng = Rng(0x5851_f42d_4c95_7f2d);
    let mut scene = Scene::new(&mut rng, 32);
    let (mut window, target) = new_window();
    let (mut reference, reference_target) = new_window();
    window.apply(&scene.full());
    // Pooled shells, as the mailbox's: a fold needs room it never grows.
    let mut accumulated = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let mut newer = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let mut full;
    let (mut folds, mut fulls, mut rekeyed_frames, mut unrendered) = (0u32, 0u32, 0u32, 0u32);
    let (mut damaged, mut identical) = (0u32, 0u32);
    for frame in 1..=FRAMES {
        let delta = if rng.below(100) == 0 {
            fulls += 1;
            full = scene.full();
            &full
        } else {
            accumulated.reset();
            scene.edit(&mut rng, &mut accumulated);
            // Frames the drawing thread missed, folded into this one.
            for _ in 0..rng.below(4).saturating_sub(1) {
                newer.reset();
                scene.edit(&mut rng, &mut newer);
                let report = accumulated.absorb_newer(&newer);
                assert!(!report.overflowed, "frame {frame}");
                folds += 1;
            }
            &accumulated
        };
        rekeyed_frames += u32::from(!delta.rekeys().is_empty());
        window.apply(delta);
        if rng.below(3) == 0 {
            unrendered += 1;
            continue;
        }
        // The window under test draws with damage; the reference, a new
        // window's whole picture.
        match window.render(&target).outcome {
            Outcome::Damaged(_) => damaged += 1,
            Outcome::IdenticalComposite => identical += 1,
            _ => {}
        }
        reference.apply(&scene.full());
        reference.render_full(&reference_target);
        let differ = differing(
            &target.read_pixels(&shared),
            &reference_target.read_pixels(&shared),
        );
        assert_eq!(differ, 0, "frame {frame}: {differ} pixels differ");
    }
    let store = window.counters().store;
    eprintln!(
        "rekeys: {FRAMES} frames, {rekeyed_frames} with rekeys, {} keys written, {} fallbacks, \
         {folds} folds, {fulls} FULL, {unrendered} not rendered, {} sorts, {damaged} damaged, \
         {identical} identical",
        store.rekeys, store.rekey_fallbacks, store.sorts
    );
    assert!(damaged > 100, "frames drawn as damage ran");
    assert!(folds > 500 && fulls > 5, "the folds and FULL deltas ran");
    assert!(unrendered > 500, "applies with no sort between them ran");
    assert!(store.rekey_fallbacks > 50, "the fallback ran");
    assert!(
        u64::from(rekeyed_frames) > 2 * store.rekey_fallbacks,
        "most frames with rekeys write keys only"
    );
}
