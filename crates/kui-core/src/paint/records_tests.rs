//! The recorded bytes, pinned: the paint benches' desk
//! (`core/paint_*`, with reserves and without) and a scene of every
//! verb, through tick, pulse and FULL frames, hashed delta by delta with
//! the replay and the stored segments. The pins were taken on the code
//! before the paint path's speed-ups (the in-place quad, the FULL
//! replay's kept footprints, then its kept runs), so the speed-ups record
//! exactly what it recorded. Each scene's FULL frames keep the runs of the
//! chunks they write (counted), and the desk's FULL frames push the kept
//! runs of the chunks not written since (counted); every build checks each
//! one's length, a debug build its records. The replays write every chunk
//! from its records. Last, each scene runs two FULL frames with nothing
//! written between: the first keeps the runs of the chunks written since
//! the last FULL, the second pushes them kept (the verbs' node is written
//! every tick, so only this frame pushes its kept ones); the two record
//! alike, and their segments are the replay's. The desk records the same bytes with
//! reserves and without (one pin): a reserve sizes a node's chunk, which
//! no delta carries.
//!
//! A change that means to record other bytes takes new pins from the
//! failure message, and says why in its commit.

use std::fmt::Debug;

use kui_records::{
    FrameDelta, GlyphRec, Paint, RowIndex, Run, SeriesDrawRec, ShadowShape, SlotRef,
};

use super::{Border, CornerRadii, GradientAngle, Shadow};
use crate::ab::Desk;
use crate::cells::{Latest, LatestTx};
use crate::node::{MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use crate::phase::{Body, Config, PaintCx, Phases, Rd, lane};
use crate::slots::At;

/// FNV-1a over everything a delta carries to the drawing side.
struct Hash(u64);

impl Hash {
    const fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn word(&mut self, word: u32) {
        self.bytes(&word.to_le_bytes());
    }

    /// `value`'s `Debug` text: exact for the fields it covers (floats
    /// print their shortest round trip, `-0.0` included).
    fn debug(&mut self, value: &impl Debug) {
        self.bytes(format!("{value:?}").as_bytes());
    }

    /// The segment writes, each with its runs and their records' bytes;
    /// with the runs' arena offsets when `offsets`.
    fn segments(&mut self, delta: &FrameDelta, offsets: bool) {
        for write in delta.segments() {
            self.debug(write);
            for run in delta.runs_of(write) {
                self.run(run, offsets);
                self.bytes(delta.run_bytes(run));
            }
        }
    }

    fn run(&mut self, run: &Run, offset: bool) {
        for v in run.bounds {
            self.word(v.to_bits());
        }
        if offset {
            self.word(run.offset);
        }
        self.word(run.count);
        self.word(run.row);
        self.word(run.pad.to_bits());
        self.word(run.kind as u32);
        self.word(u32::from(run.flags));
    }

    fn delta(&mut self, delta: &FrameDelta) {
        self.word(delta.flags.bits());
        self.segments(delta, true);
        self.debug(&delta.removed());
        self.debug(&delta.order_edits());
        self.debug(&delta.rekeys());
        for row in delta.rows() {
            self.debug(&row.id);
            self.bytes(bytemuck::bytes_of(&row.row));
        }
        self.debug(&delta.removed_rows());
        for write in delta.palette_writes() {
            self.debug(write);
            self.debug(&delta.palette_entries(write));
        }
        self.debug(&delta.slot_assignments());
        self.debug(&delta.ranges());
        // Hashed only when present, so the pinned hashes of deltas with
        // no range stay as they were.
        for write in delta.ranges() {
            self.bytes(delta.range_bytes(write));
        }
        if !delta.freed_ranges().is_empty() {
            self.debug(&delta.freed_ranges());
        }
    }
}

/// A window's frames, each delta and each replay hashed in turn.
struct Frames {
    phases: Phases,
    delta: FrameDelta,
    hash: Hash,
    frames: u32,
    /// Runs hashed, so a scene that records nothing is told apart.
    runs: usize,
}

/// What a scene's frames gave.
struct Outcome {
    hash: u64,
    frames: u32,
    runs: usize,
    /// Runs FULL frames pushed as they were kept.
    kept: u64,
    /// Runs FULL frames kept.
    kept_runs: u64,
}

impl Frames {
    fn new(phases: Phases) -> Self {
        Self {
            phases,
            delta: FrameDelta::new(),
            hash: Hash::new(),
            frames: 0,
            runs: 0,
        }
    }

    fn frame(&mut self, full: bool) {
        self.delta.reset();
        self.phases.frame(full, &mut self.delta);
        self.hash.delta(&self.delta);
        self.runs += self.delta.runs().len();
        self.frames += 1;
    }

    /// Hash the replay of what the painter holds, and `nodes`' stored
    /// segments.
    fn replay(&mut self, nodes: &[NodeId]) {
        let mut replay = FrameDelta::new();
        self.phases.replay(&mut replay);
        self.hash.delta(&replay);
        self.runs += replay.runs().len();
        for &node in nodes {
            self.hash.debug(&self.phases.stored_segment(node));
        }
    }

    /// The scene's outcome, then [`Self::keeps_alike`].
    fn outcome(mut self) -> Outcome {
        let outcome = Outcome {
            hash: self.hash.0,
            frames: self.frames,
            runs: self.runs,
            kept: self.phases.paint_stats().kept_pushes,
            kept_runs: self.phases.paint_stats().kept_runs,
        };
        self.keeps_alike();
        outcome
    }

    /// Two FULL frames with nothing written between: the first keeps the
    /// runs of the chunks written since the last FULL, the second pushes
    /// them kept. The two record alike, the second pushes more kept runs,
    /// and their segments are the ones the replay writes from the records.
    fn keeps_alike(&mut self) {
        let (first, _, first_kept) = self.full();
        let (second, segments, second_kept) = self.full();
        assert_eq!(first, second, "a kept run records alike");
        assert!(
            second_kept > first_kept,
            "the second pushes more kept ({first_kept} then {second_kept})"
        );
        let mut replay = FrameDelta::new();
        self.phases.replay(&mut replay);
        let mut written = Hash::new();
        written.segments(&replay, false);
        assert_eq!(
            written.0, segments,
            "the replay writes the segments the kept runs push"
        );
    }

    /// A FULL frame: the hash of its delta, the hash of its segments (the
    /// runs' offsets left out: a FULL frame's Props pass may write to the
    /// arena before them) and the runs it pushed as kept.
    fn full(&mut self) -> (u64, u64, u64) {
        let before = self.phases.paint_stats().kept_pushes;
        self.delta.reset();
        self.phases.frame(true, &mut self.delta);
        let (mut all, mut segments) = (Hash::new(), Hash::new());
        all.delta(&self.delta);
        segments.segments(&self.delta, false);
        let kept = self.phases.paint_stats().kept_pushes - before;
        (all.0, segments.0, kept)
    }
}

/// The desk's frames: its FULL first frame, then 160 frames that tick
/// (the live chunks re-record, the grid and the strip grow) and pulse (the
/// cutoff), a FULL every 25th, the replay every 10th.
fn desk(reserves: bool) -> Outcome {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(3024, 1964, 2.0);
    let (tick, mut tick_tx) = Latest::new(phases.changes(), 0_u64);
    let (pulse, mut pulse_tx) = Latest::new(phases.changes(), 0_u64);
    let mut lease = phases.lease();
    let root = lease.root();
    let desk = Desk::mount(&mut lease, root, &tick, &pulse, reserves).expect("the desk fits");
    let nodes = [desk.grid, desk.strip, desk.cross];
    let mut run = Frames::new(phases);
    run.frame(true);
    for k in 1..=160_u64 {
        if k % 3 != 0 {
            tick_tx.store(k);
        }
        if k % 2 == 0 {
            pulse_tx.store(k);
        }
        run.frame(k % 25 == 0);
        if k % 10 == 0 {
            run.replay(&nodes);
        }
    }
    run.outcome()
}

/// A segment root drawing every verb, from its tick: what it draws, and
/// how much, changes with the tick, and some ticks draw what the one
/// before drew.
struct Verbs {
    tick: Latest<u64>,
}

impl Body for Verbs {
    #[allow(clippy::too_many_lines)]
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let t = rd.latest(&self.tick);
        // Every third tick draws what the one before drew.
        let s = (t - t / 3) as f32;
        let (own, other) = (cx.row(0).expect("row 0"), cx.row(1).expect("row 1"));
        let shadow = Shadow {
            paint: Paint::slot(7),
            shape: ShadowShape::new([1.0 + s * 0.25, 2.0], 3.0 + s * 0.5, s % 3.0 - 1.0),
        };
        cx.outer_shadow([4.0, 4.0, 60.0, 30.0], CornerRadii::all(6.0), shadow);
        // A hard shadow (sigma 0), a NaN one (records 0) and one whose
        // spread shrinks it past nothing.
        cx.outer_shadow(
            [4.0, 34.0, 60.0, 60.0],
            CornerRadii::all(2.0),
            Shadow {
                paint: Paint::slot(7),
                shape: ShadowShape::new([0.0, 1.0], 0.0, 2.0),
            },
        );
        cx.outer_shadow(
            [4.0, 64.0, 60.0, 90.0],
            CornerRadii::all(0.0),
            Shadow {
                paint: Paint::slot(7),
                shape: ShadowShape::new([0.0, 1.0], f32::NAN, -40.0),
            },
        );
        cx.fill_rect([10.0 + s, 10.0, 50.0, 0.5 + s], Paint::slot(1));
        cx.fill_rect([10.0, 12.0, 11.5, 40.0], Paint::slot(2));
        cx.fill_rrect(
            [12.0, 12.0, 48.0, 28.0],
            CornerRadii::all(4.0 + s),
            Paint::slot(3),
        );
        cx.fill_rrect_soft(
            [12.5, 12.25, 47.75, 27.5],
            CornerRadii::all(3.0),
            Paint::slot(4),
        );
        let ring = Border {
            paint: Paint::slot(5),
            width: 1.0 + s % 2.0,
        };
        cx.fill_rrect_bordered(
            [20.0, 20.0, 40.0, 26.0],
            CornerRadii::all(2.0),
            Paint::slot(6),
            ring,
        );
        cx.fill_rrect_bordered(
            [20.0, 30.0, 40.0, 36.0],
            CornerRadii::all(0.0),
            Paint::slot(6),
            Border {
                paint: Paint::slot(5),
                width: 0.0,
            },
        );
        cx.fill_rrect_gradient(
            [0.0, 40.0, 64.0, 48.0],
            CornerRadii::all(0.0),
            Paint::slot(8),
            Paint::slot(9),
            GradientAngle::deg(90.0 + s),
        );
        cx.fill_rrect_gradient_bordered(
            [0.0, 50.0, 64.0, 58.0],
            CornerRadii::all(3.0),
            Paint::slot(8),
            Paint::slot(9),
            GradientAngle::deg(180.0),
            ring,
        );
        cx.stroke_rrect([2.0, 2.0, 62.0, 62.0], CornerRadii::all(8.0), ring);
        cx.inset_shadow([12.0, 12.0, 48.0, 28.0], CornerRadii::all(4.0), shadow);
        cx.inset_shadow_pair(
            [12.0, 30.0, 48.0, 46.0],
            CornerRadii::all(4.0),
            shadow,
            Paint::slot(10),
        );
        cx.draw_line([0.0, 0.5 * s], [64.0, 0.5 * s], 1.0, Paint::slot(11));
        cx.draw_hairline([0.0, 63.75], [64.0, 63.75], Paint::slot(11));
        // Glyphs, then quads again: a new quad run after a given run.
        let slot = SlotRef::new(1 + (t % 4) as u32, 1).expect("a slot");
        let row = cx.row;
        let glyph = GlyphRec::new([20.0 + s, 50.0], slot, Paint::slot(12), row);
        cx.push_given(&glyph, [20.0, 40.0, 28.0 + s, 52.0], 0.5);
        cx.push_given(&glyph, [24.0, 41.0, 32.0, 53.0], 2.0);
        let count = 1 + (t % 3) as usize;
        let glyphs =
            (0..count).map(|k| GlyphRec::new([k as f32 * 8.0, 70.0], slot, Paint::slot(12), row));
        cx.scratch.push_glyph_run(
            row,
            [0.0, 60.0, 8.0 * count as f32, 72.0],
            1.5,
            count,
            glyphs,
            kui_records::Run::SLIM,
        );
        cx.fill_rect([0.0, 80.0, 64.0, 81.0], Paint::slot(1));
        let series = SeriesDrawRec::line(3, 0, Paint::slot(1), 1.0, row);
        cx.push_given(&series, [0.0, 82.0, 64.0, 90.0], 0.0);
        // Groups: quads of three rows in one quad run.
        cx.fill_rect([0.0, 92.0, 8.0, 100.0], Paint::slot(2));
        cx.group(own, |cx| {
            cx.fill_rect([0.0, 0.0, 8.0 + s, 8.0], Paint::slot(3));
            cx.outer_shadow([0.0, 0.0, 8.0, 8.0], CornerRadii::all(1.0), shadow);
        });
        cx.group(other, |cx| {
            cx.fill_rrect([1.0, 1.0, 7.0, 7.0], CornerRadii::all(2.0), Paint::slot(4));
            cx.draw_line([0.0, 4.0], [8.0, 4.0], 2.0, Paint::slot(5));
        });
        cx.fill_rect([10.0, 92.0, 18.0, 100.0], Paint::slot(2));
        // Records that grow past the reserve on some ticks.
        for k in 0..(t % 7) * 6 {
            let x = k as f32 * 3.0;
            cx.fill_rect(
                [x, 110.0, x + 2.0, 112.0 + s],
                Paint::slot(1 + (k % 5) as u16),
            );
        }
    }
}

/// Every verb's frames: 90 ticks, a FULL every 20th, the replay every
/// 7th.
fn verbs() -> Outcome {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(800, 600, 2.0);
    let (tick, mut tick_tx): (Latest<u64>, LatestTx<u64>) = Latest::new(phases.changes(), 0_u64);
    let mut lease = phases.lease();
    let root = lease.root();
    let spec = MountSpec {
        reserve: RecordReserve::NONE
            .records(kui_records::KindId::Quad, 24)
            .records(kui_records::KindId::Line, 3)
            .glyph_run(4),
        rows: 2,
        ..MountSpec::new(NodeKind::new(1))
    }
    .segment(SegmentSpec {
        overlay: false,
        root: true,
    });
    let node = lease
        .mount(Some(root), At::End, spec, Verbs { tick: tick.clone() })
        .expect("a mount");
    let nodes = [node];
    let mut run = Frames::new(phases);
    run.frame(true);
    for k in 1..=90_u64 {
        tick_tx.store(k);
        run.frame(k % 20 == 0);
        if k % 7 == 0 {
            run.replay(&nodes);
        }
    }
    run.outcome()
}

#[track_caller]
fn pinned(scene: &str, got: &Outcome, want: u64, frames: u32, pushes_kept: bool) {
    assert_eq!(got.frames, frames, "{scene}: the frames run");
    assert!(got.runs > 0, "{scene}: runs recorded");
    assert!(got.kept_runs > 0, "{scene}: runs kept");
    assert_eq!(
        got.kept > 0,
        pushes_kept,
        "{scene}: runs pushed as kept ({})",
        got.kept
    );
    assert_eq!(
        got.hash, want,
        "{scene} recorded other bytes than the pin (got {:#018x}, pinned {want:#018x})",
        got.hash
    );
}

#[test]
fn the_desk_records_its_pinned_bytes_with_reserves() {
    pinned(
        "desk, reserves",
        &desk(true),
        0x312d_25e5_cf4d_3435,
        161,
        true,
    );
}

#[test]
fn the_desk_records_its_pinned_bytes_without_reserves() {
    pinned(
        "desk, no reserves",
        &desk(false),
        0x312d_25e5_cf4d_3435,
        161,
        true,
    );
}

#[test]
fn every_verb_records_its_pinned_bytes() {
    pinned("verbs", &verbs(), 0xdb0e_b985_d451_11d6, 91, false);
}

/// The positive control: the pin sees a change of one bit in one record.
#[test]
fn the_pin_sees_one_bit() {
    let mut delta = FrameDelta::new();
    let mut hashes = Vec::new();
    for bits in [0_u32, 1] {
        delta.reset();
        let row = RowIndex::new(1).expect("a row");
        let quad = kui_records::QuadRec::new(
            [0.0, 0.0, f32::from_bits(0x4120_0000 | bits), 10.0],
            Paint::slot(1),
            row,
        );
        let mut segment = delta.begin_segment(kui_records::SegmentHeader {
            id: kui_records::SegmentId::new(1, 1).expect("an id"),
            layer: kui_records::Layer::Base,
            root_row: row,
            order_key: 0,
            clip_group: 0,
        });
        segment.push(&[quad]);
        segment.finish();
        let mut hash = Hash::new();
        hash.delta(&delta);
        hashes.push(hash.0);
    }
    assert_ne!(hashes[0], hashes[1]);
}
