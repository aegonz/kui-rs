//! Series ranges on the drawing thread: a range's points reach the points
//! slab, a rewrite while a submission reads the slab keeps that
//! submission's bytes, and frees, stale generations and FULL deltas leave
//! nothing live.

mod common;

use std::time::Duration;

use common::busy_pass;
use kui_records::{
    DeltaFlags, FrameDelta, Layer, Paint, PropId, QuadRec, RangeId, RowIndex, RowKind, RowLocal,
    SegmentHeader, SegmentId, flags,
};
use kui_render::{DeviceShared, Outcome, RetainedTarget, WindowRenderer};
use kui_types::Color;

const SIZE: u32 = 64;
/// The busy frames' target, as store.rs's: a pass long enough that a pause
/// between its submit and the apply that reads it cannot let it finish.
const BUSY_SIZE: u32 = 256;
const BUSY_ITERATIONS: u32 = 20_000;

fn id(index: u32, generation: u32) -> RangeId {
    RangeId::new(index, generation).expect("24-bit index")
}

fn points(count: u32, y: f32) -> Vec<[f32; 2]> {
    (0..count).map(|i| [i as f32, y]).collect()
}

fn bytes(points: &[[f32; 2]]) -> Vec<u8> {
    bytemuck::cast_slice(points).to_vec()
}

/// A delta writing each `(index, generation, points)` under plot row 1.
fn writes(flags: DeltaFlags, ranges: &[(u32, u32, &[[f32; 2]])]) -> FrameDelta {
    let mut delta = FrameDelta::new();
    delta.flags.insert(flags);
    let plot = PropId::new(1, 0).expect("24-bit index");
    for &(index, generation, points) in ranges {
        delta
            .write_range(id(index, generation), plot, 0.0, points, false)
            .expect("fits");
    }
    delta
}

fn readback(shared: &DeviceShared, len: u64) -> wgpu::Buffer {
    shared.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("range readback"),
        size: len,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// The bytes of `buffer` once every submission so far is done.
fn read(shared: &DeviceShared, buffer: &wgpu::Buffer) -> Vec<u8> {
    let encoder = shared
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let index = shared
        .submit(encoder.finish())
        .expect("a live device submits");
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    shared
        .wait(&index, Duration::from_secs(10))
        .expect("the readback completes");
    let data = slice.get_mapped_range().expect("mapped").to_vec();
    buffer.unmap();
    data
}

/// A frame the GPU is still running when this returns: the busy pass,
/// then a copy of the points slab's first `len` bytes into `into`.
fn busy_copy(
    window: &mut WindowRenderer,
    target: &RetainedTarget,
    busy: &wgpu::RenderPipeline,
    into: &wgpu::Buffer,
    len: u64,
) {
    let slab = window.range_points_buffer().expect("a range was written");
    window.render_full_after(target, |encoder| {
        busy_pass(encoder, busy, target);
        encoder.copy_buffer_to_buffer(&slab, 0, into, 0, len);
    });
}

/// The slab's first `len` bytes now, through a frame of the window's own.
fn slab_now(
    window: &mut WindowRenderer,
    target: &RetainedTarget,
    shared: &DeviceShared,
    len: u64,
) -> Vec<u8> {
    let into = readback(shared, len);
    let slab = window.range_points_buffer().expect("a range was written");
    window.render_full_after(target, |encoder| {
        encoder.copy_buffer_to_buffer(&slab, 0, &into, 0, len);
    });
    read(shared, &into)
}

/// The rewrite of a range in its own block while a frame reads the block
/// is staged: the running frame copies out the old points, and the next
/// frame's slab holds the new ones. A rewrite written in place would land
/// in the block under the running frame's copy.
#[test]
fn a_rewrite_while_a_frame_reads_the_block_keeps_that_frame_s_points() {
    common::busy_group();
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let (mut window, target) = common::window(&shared, BUSY_SIZE, BUSY_SIZE);
    let (old, new) = (points(16, 1.0), points(16, 2.0));
    let len = (old.len() * 8) as u64;
    window.apply(&writes(DeltaFlags::FULL, &[(0, 1, &old)]));
    assert_eq!(slab_now(&mut window, &target, &shared, len), bytes(&old));

    let running = readback(&shared, len);
    busy_copy(&mut window, &target, &busy, &running, len);
    let staged = window.counters().upload.bytes_staged;
    let report = window.apply(&writes(DeltaFlags::EMPTY, &[(0, 1, &new)]));
    assert!(!report.in_place, "the busy frame still runs");
    let staged_now = window.counters().upload.bytes_staged;
    // The picture first: the running frame copied out the old points.
    assert_eq!(
        read(&shared, &running),
        bytes(&old),
        "the running frame's points"
    );
    assert_eq!(slab_now(&mut window, &target, &shared, len), bytes(&new));
    assert!(
        staged_now >= staged + len,
        "the rewrite of a block a frame reads is staged"
    );
}

/// A rewrite at another size takes a fresh block, written in place, and
/// the old block keeps its points until the frame that reads it is done.
#[test]
fn a_rewrite_at_another_size_takes_a_fresh_block_and_spares_the_old_one() {
    common::busy_group();
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let (mut window, target) = common::window(&shared, BUSY_SIZE, BUSY_SIZE);
    let (old, longer) = (points(16, 1.0), points(40, 3.0));
    let len = (old.len() * 8) as u64;
    window.apply(&writes(DeltaFlags::FULL, &[(0, 1, &old)]));
    window.render_full(&target);

    let running = readback(&shared, len);
    busy_copy(&mut window, &target, &busy, &running, len);
    let fresh = window.counters().upload.bytes_fresh;
    let report = window.apply(&writes(DeltaFlags::EMPTY, &[(0, 1, &longer)]));
    assert!(!report.in_place, "the busy frame still runs");
    assert!(
        window.counters().upload.bytes_fresh >= fresh + (longer.len() * 8) as u64,
        "a fresh block is written in place on a staged frame"
    );
    assert_eq!(
        read(&shared, &running),
        bytes(&old),
        "the old block is spared"
    );
    assert_eq!(window.counters().store.ranges.live_points, 64);
}

/// A series past the points slab grows it, and the grown slab keeps the
/// points of every range already live: one that kept none would leave a
/// chart on screen flat until its data changed.
#[test]
fn a_slab_grown_for_a_long_series_keeps_a_small_range_s_points() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let (small, long) = (points(16, 1.0), points(5000, 2.0));
    let len = (small.len() * 8) as u64;
    window.apply(&writes(DeltaFlags::FULL, &[(0, 1, &small)]));
    assert_eq!(slab_now(&mut window, &target, &shared, len), bytes(&small));
    let slab = |window: &WindowRenderer| {
        window
            .range_points_buffer()
            .expect("a range was written")
            .size()
    };
    let before = slab(&window);
    window.apply(&writes(DeltaFlags::EMPTY, &[(1, 1, &long)]));
    assert!(slab(&window) > before, "the slab grew");
    assert_eq!(
        slab_now(&mut window, &target, &shared, len),
        bytes(&small),
        "the small range's points moved to the grown slab"
    );
}

/// A free hands the block back once no frame reads it; a write of a freed
/// or older generation is refused; a FULL delta drops every range.
#[test]
fn frees_stale_writes_and_full_deltas_leave_nothing_live() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let some = points(5, 1.0);
    window.apply(&writes(DeltaFlags::FULL, &[(0, 1, &some), (3, 2, &some)]));
    window.render_full(&target);
    let stats = window.counters().store.ranges;
    assert_eq!((stats.live, stats.live_points, stats.writes), (2, 16, 2));

    let mut free = FrameDelta::new();
    free.free_range(id(3, 2));
    window.apply(&free);
    window.render_full(&target);
    let stats = window.counters().store.ranges;
    assert_eq!((stats.live, stats.live_points, stats.frees), (1, 8, 1));

    window.apply(&writes(DeltaFlags::EMPTY, &[(3, 2, &some), (0, 0, &some)]));
    let stats = window.counters().store.ranges;
    assert_eq!(stats.stale, 2, "a freed generation and an older one");
    assert_eq!(stats.live, 1);

    window.apply(&writes(DeltaFlags::FULL, &[]));
    window.render_full(&target);
    let stats = window.counters().store.ranges;
    assert_eq!((stats.live, stats.live_points), (0, 0));
}

/// A range freed while a frame reads its block keeps the block from the
/// next range of the same size until that frame is done: the running
/// frame copies out the freed range's points, not the new range's.
#[test]
fn a_freed_block_a_frame_reads_is_not_handed_to_another_range() {
    common::busy_group();
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let (mut window, target) = common::window(&shared, BUSY_SIZE, BUSY_SIZE);
    let (old, other) = (points(16, 1.0), points(16, 5.0));
    let len = (old.len() * 8) as u64;
    window.apply(&writes(DeltaFlags::FULL, &[(0, 1, &old)]));
    window.render_full(&target);

    let running = readback(&shared, len);
    busy_copy(&mut window, &target, &busy, &running, len);
    let mut free = FrameDelta::new();
    free.free_range(id(0, 1));
    let report = window.apply(&free);
    assert!(!report.in_place, "the busy frame still runs");
    window.apply(&writes(DeltaFlags::EMPTY, &[(1, 1, &other)]));
    assert_eq!(
        read(&shared, &running),
        bytes(&old),
        "the running frame's points"
    );
    assert_eq!(window.counters().store.ranges.live, 1);
}

/// Whether a damaged rect holds the box `[x0, y0, x1, y1]`.
fn holds(rects: &[[u32; 4]], [x0, y0, x1, y1]: [u32; 4]) -> bool {
    rects
        .iter()
        .any(|r| r[0] <= x0 && r[1] <= y0 && r[2] >= x1 && r[3] >= y1)
}

/// A range written or freed damages its plot row's clip box; a range of
/// a node in the overlay band damages nothing (the band is drawn over the
/// retained picture in every composite).
#[test]
fn a_range_change_damages_its_plot_row_s_box_and_a_band_range_none() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let plot = PropId::new(1, 0).expect("24-bit index");
    let mut first = FrameDelta::new();
    first.flags.insert(DeltaFlags::FULL);
    let mut row = RowLocal::new(None, RowKind::Clip);
    row.params = [8.0, 16.0, 24.0, 40.0];
    first.write_row(plot, row);
    window.apply(&first);
    // A picture `render` drew: only then does a change note its damage.
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    let some = points(5, 1.0);
    let clip = [8, 16, 24, 40];
    for (index, in_band) in [(0, false), (1, true)] {
        let mut write = FrameDelta::new();
        write
            .write_range(id(index, 1), plot, 0.0, &some, in_band)
            .expect("fits");
        window.apply(&write);
        window.render(&target);
        assert_eq!(
            holds(window.damage_rects(), clip),
            !in_band,
            "a write (band {in_band}): {:?}",
            window.damage_rects()
        );
        let mut free = FrameDelta::new();
        free.free_range(id(index, 1));
        window.apply(&free);
        window.render(&target);
        assert_eq!(
            holds(window.damage_rects(), clip),
            !in_band,
            "a free (band {in_band}): {:?}",
            window.damage_rects()
        );
    }
}

/// A range of a node in the overlay band redraws the band: its write and
/// its free each owe the band a composite, as a band segment's change
/// does (the band is drawn over the retained picture, so a range drawn in
/// it shows only through one). A range outside the band owes none.
#[test]
fn a_range_change_in_the_band_redraws_the_band() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let plot = PropId::new(1, 0).expect("24-bit index");
    let mut first = FrameDelta::new();
    first.flags.insert(DeltaFlags::FULL);
    first.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    let mut row = RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip);
    row.params = [8.0, 16.0, 24.0, 40.0];
    first.write_row(plot, row);
    let mut band = first.begin_segment(SegmentHeader {
        id: SegmentId::new(0, 0).expect("small segment id"),
        layer: Layer::Overlay,
        root_row: RowIndex::ZERO,
        order_key: 0,
        clip_group: 0,
    });
    let quad = QuadRec::new(
        [8.0, 16.0, 24.0, 40.0],
        Paint::Literal(Color::rgb(240, 200, 20)),
        RowIndex::new(1).expect("row 1"),
    )
    .with_common_flags(flags::SNAP);
    band.push(&[quad]);
    band.finish();
    window.apply(&first);
    window.render(&target);
    let _ = common::read_composited(&shared, &mut window, &target);
    assert!(window.has_band() && !window.has_band_work());
    let some = points(5, 1.0);
    for (index, in_band) in [(0, false), (1, true)] {
        let mut write = FrameDelta::new();
        write
            .write_range(id(index, 1), plot, 0.0, &some, in_band)
            .expect("fits");
        window.apply(&write);
        window.render(&target);
        assert_eq!(window.has_band_work(), in_band, "a write (band {in_band})");
        let _ = common::read_composited(&shared, &mut window, &target);
        let mut free = FrameDelta::new();
        free.free_range(id(index, 1));
        window.apply(&free);
        window.render(&target);
        assert_eq!(window.has_band_work(), in_band, "a free (band {in_band})");
        let _ = common::read_composited(&shared, &mut window, &target);
    }
}

/// A range's points and header count as range bytes, never as record
/// bytes: a frame that writes only a range writes 0 record bytes, so a
/// row watching record bytes (a pan, a hover) does not count a chart's
/// points.
#[test]
fn a_range_write_counts_range_bytes_and_no_record_bytes() {
    let shared = common::shared();
    let (mut window, _target) = common::window(&shared, SIZE, SIZE);
    let some = points(64, 1.0);
    let report = window.apply(&writes(DeltaFlags::FULL, &[(0, 1, &some)]));
    assert_eq!(report.record_bytes, 0);
    assert!(
        report.range_bytes >= std::mem::size_of_val(some.as_slice()) as u64,
        "the points at least: {}",
        report.range_bytes
    );
    let report = window.apply(&FrameDelta::new());
    assert_eq!((report.record_bytes, report.range_bytes), (0, 0));
}

/// A range under a hidden plot row damages nothing: neither an empty plot
/// (a clip row with no box and opacity 0, which would take its parent's
/// box) nor a plot whose parent is hidden. Under a parent that clips the
/// window to its middle, an empty plot would otherwise damage the
/// parent's whole box. A plot at half opacity is not hidden: a range
/// under it damages its box.
#[test]
fn a_range_under_a_hidden_plot_row_damages_nothing() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let panel = PropId::new(1, 0).expect("24-bit index");
    let empty = PropId::new(2, 0).expect("24-bit index");
    let hidden_panel = PropId::new(3, 0).expect("24-bit index");
    let under_hidden = PropId::new(4, 0).expect("24-bit index");
    let half = PropId::new(5, 0).expect("24-bit index");
    let mut first = FrameDelta::new();
    first.flags.insert(DeltaFlags::FULL);
    first.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    let mut row = RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip);
    row.params = [4.0, 4.0, 60.0, 60.0];
    first.write_row(panel, row);
    // An empty plot, as a plot map with no area gives it.
    let mut row = RowLocal::new(Some(RowIndex::new(1).expect("row 1")), RowKind::Clip);
    row.opacity = 0.0;
    first.write_row(empty, row);
    let mut row = RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip);
    row.params = [4.0, 4.0, 60.0, 60.0];
    row.opacity = 0.0;
    first.write_row(hidden_panel, row);
    let mut row = RowLocal::new(Some(RowIndex::new(3).expect("row 3")), RowKind::Clip);
    row.params = [8.0, 16.0, 24.0, 40.0];
    first.write_row(under_hidden, row);
    let mut row = RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip);
    row.params = [8.0, 16.0, 24.0, 40.0];
    row.opacity = 0.5;
    first.write_row(half, row);
    window.apply(&first);
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    let some = points(5, 1.0);
    for (index, plot) in [(0, empty), (1, under_hidden)] {
        let mut write = FrameDelta::new();
        write
            .write_range(id(index, 1), plot, 0.0, &some, false)
            .expect("fits");
        window.apply(&write);
        let report = window.render(&target);
        assert_eq!(
            (report.outcome, window.damage_rects()),
            (Outcome::IdenticalComposite, &[][..]),
            "a write under plot {index}"
        );
        let mut free = FrameDelta::new();
        free.free_range(id(index, 1));
        window.apply(&free);
        let report = window.render(&target);
        assert_eq!(
            (report.outcome, window.damage_rects()),
            (Outcome::IdenticalComposite, &[][..]),
            "a free under plot {index}"
        );
    }
    let mut write = FrameDelta::new();
    write
        .write_range(id(2, 1), half, 0.0, &some, false)
        .expect("fits");
    window.apply(&write);
    window.render(&target);
    assert!(
        holds(window.damage_rects(), [8, 16, 24, 40]),
        "a write under the half-opaque plot: {:?}",
        window.damage_rects()
    );
}

/// A plot row shown again with no range write redraws its box: a range
/// written while its row was hidden damaged nothing, so the row's own
/// change (opacity 0 to 1) must damage the box it now draws in.
#[test]
fn a_hidden_plot_row_shown_again_damages_its_box() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let plot = PropId::new(1, 0).expect("24-bit index");
    let mut first = FrameDelta::new();
    first.flags.insert(DeltaFlags::FULL);
    first.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    let mut row = RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip);
    row.params = [8.0, 16.0, 24.0, 40.0];
    row.opacity = 0.0;
    first.write_row(plot, row);
    window.apply(&first);
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    let mut write = FrameDelta::new();
    write
        .write_range(id(0, 1), plot, 0.0, &points(5, 1.0), false)
        .expect("fits");
    window.apply(&write);
    let report = window.render(&target);
    assert_eq!(
        (report.outcome, window.damage_rects()),
        (Outcome::IdenticalComposite, &[][..]),
        "a write under the hidden plot"
    );
    let mut show = FrameDelta::new();
    row.opacity = 1.0;
    show.write_row(plot, row);
    window.apply(&show);
    let report = window.render(&target);
    assert_ne!(report.outcome, Outcome::IdenticalComposite, "the row shown");
    assert!(
        holds(window.damage_rects(), [8, 16, 24, 40]),
        "the shown plot's box: {:?}",
        window.damage_rects()
    );
}
