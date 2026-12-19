//! Series draws as a drawn kind: each pipeline draws its records' strips
//! (34 vertices a line's, 40 an area's) and, with no range written, no pixel, in a
//! frame drawn whole or damaged; a run that changes mode draws in its new
//! pipeline. The series bind group (group 2) binds each series slab once the
//! window makes it, and binds it again when it grows; before the window draws
//! series no series bind group exists, and once it draws series a zeroed
//! stand-in fills any range slab not made yet. A window with no chart makes no
//! slab, and a device with no chart no stand-in. A slab a frame makes is made
//! at the size the frame needs (the series-draw slab with room to spare), with
//! no growth after it, and waits for no GPU.

mod common;

use std::time::Duration;

use kui_records::{
    DeltaFlags, EmitterBlend, EmitterCurve, EmitterRec, FrameDelta, Layer, Paint, PaletteEntry,
    PresentTime, PropId, QuadRec, RangeId, RingSpec, RowIndex, RowKind, RowLocal, SegmentHeader,
    SegmentId, SeriesDrawRec,
};
use kui_render::{DeviceShared, Outcome, RetainedTarget, WindowConfig, WindowRenderer};

const SIZE: u32 = 64;
/// The box the series runs of most scenes here cover.
const BOX: [f32; 4] = [0.0, 0.0, 64.0, 64.0];

fn header(index: u32) -> SegmentHeader {
    SegmentHeader {
        id: SegmentId::new(index, 0).expect("small index"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: u64::from(index),
        clip_group: 0,
    }
}

/// Segment `index` of `delta`: one run of `records` over `bounds`, with
/// the run flags its records allow.
fn push_series(delta: &mut FrameDelta, index: u32, records: &[SeriesDrawRec], bounds: [f32; 4]) {
    let flags = records
        .iter()
        .fold(u8::MAX, |flags, draw| flags & draw.run_class());
    let mut segment = delta.begin_segment(header(index));
    segment
        .push_with_bounds_flagged(records, bounds, 1.0, flags)
        .expect("one row");
    segment.finish();
}

/// A FULL delta: the root row, an opaque palette entry, and one segment
/// per entry of `series`, each one run over `bounds`; then `quad`, when
/// given, as the last segment.
fn scene_in(series: &[Vec<SeriesDrawRec>], bounds: [f32; 4], quad: Option<QuadRec>) -> FrameDelta {
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    let red = PaletteEntry {
        rgba: [1.0, 0.0, 0.0, 1.0],
    };
    delta.write_palette(0, &[red, red]).expect("palette fits");
    for (index, records) in series.iter().enumerate() {
        push_series(&mut delta, index as u32, records, bounds);
    }
    if let Some(quad) = quad {
        let mut segment = delta.begin_segment(header(series.len() as u32));
        segment.push(&[quad]);
        segment.finish();
    }
    delta
}

/// [`scene_in`] over [`BOX`].
fn scene(series: &[Vec<SeriesDrawRec>], quad: Option<QuadRec>) -> FrameDelta {
    scene_in(series, BOX, quad)
}

fn line(chunk: u32) -> SeriesDrawRec {
    SeriesDrawRec::line(0, chunk, Paint::slot(1), 1.0, RowIndex::ZERO)
}

fn area(chunk: u32) -> SeriesDrawRec {
    SeriesDrawRec::area(0, chunk, Paint::slot(1), 0.0, RowIndex::ZERO)
}

/// `count` line records, chunk by chunk.
fn lines(count: u32) -> Vec<SeriesDrawRec> {
    (0..count).map(line).collect()
}

fn quad() -> QuadRec {
    QuadRec::new([8.0, 8.0, 24.0, 24.0], Paint::slot(1), RowIndex::ZERO)
}

/// The vertices a frame drawn whole asks for, and its pixels.
fn draw(
    window: &mut WindowRenderer,
    target: &RetainedTarget,
    shared: &DeviceShared,
    delta: &FrameDelta,
) -> (u64, Vec<u8>) {
    window.apply(delta);
    let before = window.counters().encode.vertices;
    window.render_full(target);
    let vertices = window.counters().encode.vertices - before;
    (vertices, target.read_pixels(shared))
}

/// Series runs of each mode draw their strips through their mode's
/// pipeline with no validation error, 34 vertices a line record and 40 an
/// area's (with a line on top or not), and change no pixel; a quad in the
/// same scene does (the reads see a draw).
#[test]
fn each_series_mode_draws_its_strips_and_no_pixel() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    // The scene's own draws (a fill, when any) count in every frame.
    let (none, empty) = draw(&mut window, &target, &shared, &scene(&[], None));
    let runs = vec![
        vec![line(0), line(1), line(2)],
        vec![area(0), area(1)],
        vec![area(0).with_line(Paint::slot(1), 1.0)],
        vec![line(3), area(3)],
    ];
    let (vertices, pixels) = draw(&mut window, &target, &shared, &scene(&runs, None));
    assert_eq!(
        vertices - none,
        3 * 34 + 2 * 40 + 40 + 2 * 40,
        "lines' strips, areas', an area with a line's, and a mixed run's in the pipeline \
         that draws every record"
    );
    assert_eq!(
        pixels, empty,
        "records whose range holds no points draw nothing"
    );
    let (vertices, pixels) = draw(&mut window, &target, &shared, &scene(&runs, Some(quad())));
    assert_eq!(vertices - none, 3 * 34 + 5 * 40 + 4, "and the quad's strip");
    assert_ne!(pixels, empty, "the quad draws");
}

/// A delta (not FULL) that writes segment `index` again with `records`
/// over [`BOX`].
fn rewrite(index: u32, records: &[SeriesDrawRec]) -> FrameDelta {
    let mut delta = FrameDelta::new();
    push_series(&mut delta, index, records, BOX);
    delta
}

/// A run whose records change mode, and nothing else, draws through its
/// new mode's pipeline on the next frame: the lists are built again, and
/// the run's draw no longer joins its old neighbour's.
#[test]
fn a_series_run_that_changes_mode_draws_in_its_new_mode() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let (none, _) = draw(&mut window, &target, &shared, &scene(&[], None));
    let runs = vec![vec![line(0), line(1), line(2)], vec![line(3), line(4)]];
    let (vertices, _) = draw(&mut window, &target, &shared, &scene(&runs, None));
    assert_eq!(vertices - none, 5 * 34, "five lines");
    let areas = rewrite(1, &[area(3), area(4)]);
    let (vertices, _) = draw(&mut window, &target, &shared, &areas);
    assert_eq!(vertices - none, 3 * 34 + 2 * 40, "two lines became areas");
    let again = rewrite(1, &[line(3), line(4)]);
    let (vertices, _) = draw(&mut window, &target, &shared, &again);
    assert_eq!(vertices - none, 5 * 34, "and lines again");
}

/// A damaged frame draws series runs through their own pipelines too: its
/// lists cut a bucket where the pipeline changes, as a whole frame's do.
#[test]
fn a_damaged_frame_draws_series_in_their_own_pipelines() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, 240, 180);
    let at = [20.0, 20.0, 60.0, 50.0];
    window.apply(&scene_in(&[lines(2), vec![area(0)]], at, None));
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    // The lines widen: their box is damaged, and the area under it drawn
    // again with them.
    let mut wider = lines(2);
    for draw in &mut wider {
        draw.width = 2.0;
    }
    let mut delta = FrameDelta::new();
    push_series(&mut delta, 0, &wider, at);
    window.apply(&delta);
    let before = window.counters().encode.vertices;
    let report = window.render(&target);
    assert_eq!(report.outcome, Outcome::Damaged(1), "{report:?}");
    assert_eq!(
        window.counters().encode.vertices - before,
        2 * 34 + 40,
        "the lines in their pipeline, the area in its own"
    );
}

/// A window's first series records make the series-draw slab at the size
/// the frame needs, with room to spare: no growth follows, so the apply
/// waits for no GPU, and a second chart as large fits with no growth
/// either. Every record draws.
#[test]
fn a_first_frame_of_series_makes_its_slab_with_room_for_more() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    window.apply(&scene(&[], Some(quad())));
    window.render_full(&target);
    let waits = window.counters().upload.upload_waits;
    let count = 200;
    window.apply(&scene(&[lines(count)], None));
    assert_eq!(
        window.counters().upload.upload_waits,
        waits,
        "no growth: the apply waited for no GPU"
    );
    let slab = window.series_draws_buffer().expect("made");
    assert!(
        slab.size() >= 2 * u64::from(count) * 48,
        "made with room for a second chart"
    );
    let mut second = FrameDelta::new();
    push_series(&mut second, 1, &lines(count), BOX);
    window.apply(&second);
    assert_eq!(
        window.counters().upload.upload_waits,
        waits,
        "the second chart fits: no growth, no wait"
    );
    let before = window.counters().encode.vertices;
    window.render_full(&target);
    assert_eq!(
        window.counters().encode.vertices - before,
        2 * u64::from(count) * 34
    );
}

/// A chart's first frame behind a busy GPU makes the series-draw slab and
/// waits for nothing, so the frame stays staged and its report says so.
#[test]
fn a_chart_s_first_frame_behind_a_busy_gpu_stays_staged() {
    common::busy_group();
    common::until_busy(first_chart_behind_busy);
}

/// One try of [`a_chart_s_first_frame_behind_a_busy_gpu_stays_staged`]:
/// `None` when the busy pass had ended by its check.
fn first_chart_behind_busy() -> Option<()> {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    window.apply(&scene(&[], Some(quad())));
    window.render_full(&target);
    while !window.poll_completion() {
        std::thread::yield_now();
    }
    let pipeline = common::busy_pipeline(&shared, 200_000);
    let busy = common::lead_busy(&shared, &pipeline, &target);
    // A frame submitted behind the busy pass: the next apply finds it
    // running.
    window.render_full(&target);
    let waits = window.counters().upload.upload_waits;
    let mut chart = FrameDelta::new();
    push_series(&mut chart, 1, &lines(200), BOX);
    let report = window.apply(&chart);
    if !common::running(&shared, &busy) {
        return None;
    }
    assert_eq!(
        window.counters().upload.upload_waits,
        waits,
        "the slab is made, not grown: no wait"
    );
    assert!(window.series_draws_buffer().is_some(), "made");
    assert!(
        !report.in_place,
        "nothing waited for the GPU: the frame stays staged"
    );
    Some(())
}

/// A device whose windows draw no chart makes no buffer for series: one
/// more buffer on the device would grow every frame's buffer tracking. Its
/// first chart makes the zeroed stand-in.
#[test]
fn a_device_with_no_chart_makes_no_series_buffer() {
    let shared = common::device(&kui_render::DeviceOptions::default());
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let apply = |window: &mut WindowRenderer, delta: &FrameDelta| {
        window.apply(delta);
        window.render_full(&target);
    };
    apply(&mut window, &scene(&[], Some(quad())));
    apply(&mut window, &scene(&[], Some(quad())));
    assert!(
        window.series_stand_in().is_none(),
        "no chart: no stand-in on the device"
    );
    assert!(
        window.slotted_series_buffers().is_none(),
        "no chart: no series bind group"
    );
    apply(&mut window, &scene(&[lines(2)], None));
    assert!(
        window.series_stand_in().is_some(),
        "the first chart makes the stand-in"
    );
}

/// A delta (not FULL) that writes segment `index` again with one quad.
fn quad_at(index: u32) -> FrameDelta {
    let mut delta = FrameDelta::new();
    let mut segment = delta.begin_segment(header(index));
    segment.push(&[quad()]);
    segment.finish();
    delta
}

/// The flips of the kinds the window's lists walk so far.
fn flips(window: &WindowRenderer) -> u64 {
    window.counters().encode.kind_flips
}

/// A window with no chart walks the three kinds before series draws, in
/// its store and in its lists, and flips nothing. Its first series draw
/// flips both to every kind (the lists at the build its new run makes,
/// counted), and that frame draws it; when its last one goes, the store
/// walks three kinds again from that frame, and the lists from that
/// frame's build (counted), which draws as before the chart.
#[test]
fn a_window_walks_the_series_kind_only_while_it_holds_a_chart() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let (plain, pixels) = draw(&mut window, &target, &shared, &scene(&[], Some(quad())));
    let (vertices, _) = draw(&mut window, &target, &shared, &quad_at(0));
    assert_eq!(vertices, plain, "the quad written again");
    assert_eq!(window.kinds_walked(), (3, 3), "a window with no chart");
    assert_eq!(flips(&window), 0, "a window with no chart");
    let (vertices, now) = draw(&mut window, &target, &shared, &rewrite(1, &lines(2)));
    assert_eq!(window.kinds_walked(), (4, 4), "the first chart");
    assert_eq!(flips(&window), 1, "the lists flip up once");
    assert_eq!(
        vertices - plain,
        2 * 34,
        "the chart's lines draw beside the quad"
    );
    assert_eq!(now, pixels, "and the quad as before");
    let (vertices, _) = draw(&mut window, &target, &shared, &rewrite(2, &[area(0)]));
    assert_eq!(window.kinds_walked(), (4, 4), "a second chart");
    assert_eq!(flips(&window), 1, "no flip while the window holds a chart");
    assert_eq!(vertices - plain, 2 * 34 + 40, "every series draw");
    let mut gone = FrameDelta::new();
    gone.remove_segment(header(1).id);
    let (vertices, _) = draw(&mut window, &target, &shared, &gone);
    assert_eq!(window.kinds_walked(), (4, 4), "a chart is left");
    assert_eq!(vertices - plain, 40, "the area is left");
    let mut gone = FrameDelta::new();
    gone.remove_segment(header(2).id);
    let (vertices, now) = draw(&mut window, &target, &shared, &gone);
    assert_eq!(window.kinds_walked(), (3, 3), "the last chart gone");
    assert_eq!(
        flips(&window),
        2,
        "the lists flip back at the frame's build"
    );
    assert_eq!(vertices, plain, "the quad alone");
    assert_eq!(now, pixels, "drawn as before the chart");
}

/// A run that changes kind in place, a quad that becomes a series draw and
/// then a quad again, flips the kinds walked as a new chart would and as
/// its going would: the change is structural, and each frame draws the run
/// in its new kind's pipeline. The frame that writes the quad over the
/// window's last line still walks every kind in the store, which frees the
/// line's records there (it held a series draw when the frame began),
/// while its build walks three; the next frame walks three in both.
#[test]
fn a_run_that_becomes_a_series_draw_in_place_flips_the_kinds_walked() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let (empty, _) = draw(&mut window, &target, &shared, &scene(&[], None));
    let (plain, pixels) = draw(&mut window, &target, &shared, &scene(&[], Some(quad())));
    assert_eq!(window.kinds_walked(), (3, 3), "a window with no chart");
    let (vertices, _) = draw(&mut window, &target, &shared, &rewrite(0, &lines(1)));
    assert_eq!(window.kinds_walked(), (4, 4), "the quad became a line");
    assert_eq!(flips(&window), 1, "the lists flip up");
    assert_eq!(vertices - empty, 34, "one line's strip, no quad's");
    let (vertices, now) = draw(&mut window, &target, &shared, &quad_at(0));
    assert_eq!(
        window.kinds_walked(),
        (4, 3),
        "the line became a quad again: the store frees it over every kind"
    );
    assert_eq!(flips(&window), 2, "the lists flip back");
    assert_eq!(vertices, plain, "the quad's strip");
    assert_eq!(now, pixels, "drawn as before");
    let (vertices, _) = draw(&mut window, &target, &shared, &quad_at(0));
    assert_eq!(window.kinds_walked(), (3, 3), "no chart left: three kinds");
    assert_eq!(flips(&window), 2, "and no flip");
    assert_eq!(vertices, plain, "the quad's strip");
}

fn range(index: u32) -> RangeId {
    RangeId::new(index, 1).expect("24-bit index")
}

/// A delta writing `count` points into range `index`, under plot row 1.
fn range_write(flags: DeltaFlags, index: u32, count: u32) -> FrameDelta {
    let mut delta = FrameDelta::new();
    delta.flags.insert(flags);
    let plot = PropId::new(1, 0).expect("24-bit index");
    let points: Vec<[f32; 2]> = (0..count).map(|i| [i as f32, 1.0]).collect();
    delta
        .write_range(range(index), plot, 0.0, &points, false)
        .expect("fits");
    delta
}

/// A window with no chart makes no series slab and no series bind group. A
/// frame with series makes the series-draw slab and builds the series bind
/// group (group 2), with the device's zeroed stand-in for each range slab
/// not made yet, so a range that is not live reads as no points. A range
/// write makes the range slabs, and the series group binds each once made,
/// and the grown one after each growth: a group left naming the old slab
/// would draw from it.
#[test]
fn the_slotted_group_binds_each_series_slab_once_made_and_again_when_it_grows() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let apply = |window: &mut WindowRenderer, delta: &FrameDelta| {
        window.apply(delta);
        window.render_full(&target);
    };
    let slots = window.slot_table_buffer();
    apply(&mut window, &scene(&[], Some(quad())));
    assert!(
        window.series_draws_buffer().is_none() && window.range_points_buffer().is_none(),
        "a window with no chart makes no series slab"
    );
    assert!(
        window.slotted_series_buffers().is_none(),
        "no series bind group until the series-draw slab is made"
    );

    apply(&mut window, &scene(&[lines(2)], None));
    let draws = window.series_draws_buffer().expect("made");
    let zeros = window.series_stand_in().expect("made with the first chart");
    assert_ne!(zeros, slots, "the stand-in is a buffer of its own");
    assert_eq!(
        window.slotted_series_buffers(),
        Some([draws.clone(), zeros.clone(), zeros.clone()]),
        "series draws made: bound"
    );

    apply(&mut window, &range_write(DeltaFlags::EMPTY, 0, 16));
    let (points, headers) = (
        window.range_points_buffer().expect("made"),
        window.range_headers_buffer().expect("made"),
    );
    assert_eq!(
        window.slotted_series_buffers(),
        Some([draws.clone(), points.clone(), headers.clone()]),
        "made: bound"
    );

    // Past the first points slab: the points slab grows.
    apply(&mut window, &range_write(DeltaFlags::EMPTY, 1, 8192));
    let grown = window.range_points_buffer().expect("made");
    assert_ne!(grown, points, "the points slab grew");
    assert_eq!(
        window.slotted_series_buffers(),
        Some([draws.clone(), grown.clone(), headers.clone()]),
        "grown points: bound"
    );

    // A range index past the first headers slab: the headers slab grows.
    apply(&mut window, &range_write(DeltaFlags::EMPTY, 100, 16));
    let more = window.range_headers_buffer().expect("made");
    assert_ne!(more, headers, "the headers slab grew");
    assert_eq!(
        window.slotted_series_buffers(),
        Some([draws.clone(), grown.clone(), more.clone()]),
        "grown headers: bound"
    );

    // More series records than the slab holds: it grows.
    apply(&mut window, &rewrite(0, &lines(2000)));
    let bigger = window.series_draws_buffer().expect("made");
    assert_ne!(bigger, draws, "the series-draw slab grew");
    assert_eq!(
        window.slotted_series_buffers(),
        Some([bigger, grown, more]),
        "grown series draws: bound"
    );
}

fn readback(shared: &DeviceShared, len: u64) -> wgpu::Buffer {
    shared.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("range readback"),
        size: len,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// The points slab's first `len` bytes, through a frame of the window's
/// own.
fn points_now(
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
    let encoder = shared
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let index = shared
        .submit(encoder.finish())
        .expect("a live device submits");
    let slice = into.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    shared
        .wait(&index, Duration::from_secs(10))
        .expect("the readback completes");
    let data = slice.get_mapped_range().expect("mapped").to_vec();
    into.unmap();
    data
}

/// A window's first range, past the points slab's first size, makes the
/// slab at the size the range needs: no growth follows, so the apply
/// waits for no GPU and copies nothing, and the points land. With no chart
/// yet no series bind group exists; the window's first series draw creates
/// the series bind group and binds the slab made before it.
#[test]
fn a_first_range_past_the_first_slab_makes_the_slab_at_its_size() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    window.apply(&scene(&[], None));
    window.render_full(&target);
    let count = 10_000u32;
    let waits = window.counters().upload.upload_waits;
    window.apply(&range_write(DeltaFlags::EMPTY, 0, count));
    assert_eq!(
        window.counters().upload.upload_waits,
        waits,
        "no growth: the apply waited for no GPU"
    );
    let slab = window.range_points_buffer().expect("made");
    let len = u64::from(count) * 8;
    assert!(slab.size() >= len, "made at the range's size");
    assert!(
        window.slotted_series_buffers().is_none(),
        "no chart yet: no series bind group"
    );
    window.apply(&rewrite(0, &lines(1)));
    assert_eq!(
        window.slotted_series_buffers().expect("made")[1],
        slab,
        "the first series draw binds the slab made before it"
    );
    // The range's block of 16,384 points lies at a multiple of its size.
    let want: Vec<[f32; 2]> = (0..count).map(|i| [i as f32, 1.0]).collect();
    let want: &[u8] = bytemuck::cast_slice(&want);
    let data = points_now(&mut window, &target, &shared, slab.size());
    let block = 16_384 * 8;
    assert!(
        (0..data.len())
            .step_by(block)
            .any(|at| data.get(at..at + want.len()) == Some(want)),
        "the points landed in the new slab"
    );
}

/// A window's first range at an index past the headers slab's first size
/// makes that slab at the size the index needs: the apply waits for no
/// GPU, and the series bind group binds it once the window's first series
/// draw creates the group (no series bind group exists until then).
#[test]
fn a_first_range_past_the_first_headers_makes_their_slab_at_its_size() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    window.apply(&scene(&[], None));
    window.render_full(&target);
    let waits = window.counters().upload.upload_waits;
    window.apply(&range_write(DeltaFlags::EMPTY, 100, 16));
    assert_eq!(
        window.counters().upload.upload_waits,
        waits,
        "no growth: the apply waited for no GPU"
    );
    let headers = window.range_headers_buffer().expect("made");
    assert!(headers.size() >= 101 * 16, "made at the index's size");
    assert!(
        window.slotted_series_buffers().is_none(),
        "no chart yet: no series bind group"
    );
    window.apply(&rewrite(0, &lines(1)));
    assert_eq!(
        window.slotted_series_buffers().expect("made")[2],
        headers,
        "the first series draw binds the slab made before it"
    );
}

/// A series run past the store budget places in the series kind's
/// transient region and uploads its transient bytes on apply.
#[test]
fn a_series_run_past_budget_uploads_from_its_transient_region() {
    let shared = common::shared();
    let config = WindowConfig {
        budget_bytes: 0,
        transient_records: 16,
        ..common::small_config()
    };
    let mut window = WindowRenderer::new(&shared, config);
    let target = RetainedTarget::new(&shared, SIZE, SIZE);
    let (none, _) = draw(&mut window, &target, &shared, &scene(&[], None));
    let count = 4u32;
    let report = window.apply(&scene(&[lines(count)], None));
    let want = u64::from(count) * size_of::<SeriesDrawRec>() as u64;
    let store = window.counters().store;
    assert_eq!(store.over_budget, 1, "{store:?}");
    assert_eq!(store.not_drawn, 0, "{store:?}");
    assert_eq!(store.transient_bytes, want, "{store:?}");
    assert_eq!(
        report.transient_bytes, want,
        "series transient bytes must be uploaded"
    );
    let before = window.counters().encode.vertices;
    window.render_full(&target);
    let vertices = window.counters().encode.vertices - before;
    assert_eq!(
        vertices - none,
        u64::from(count) * 34,
        "the transient series run still draws its strips"
    );
}

/// Build a flat 64x64 plot row at row index 1 and two horizontal series
/// ranges (range 0 at y = 12, range 1 at y = 52) into `delta`, with
/// palette slots 1 = red, 2 = green, 3 = blue.
fn interleaved_setup(delta: &mut FrameDelta) -> RowIndex {
    delta.flags.insert(DeltaFlags::FULL);
    delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    let plot_prop = PropId::new(1, 0).expect("row 1");
    let mut plot_row = RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip).with_affine([
        [1.0, 0.0],
        [0.0, 1.0],
        [0.0, 0.0],
    ]);
    plot_row.params = [0.0, 0.0, SIZE as f32, SIZE as f32];
    delta.write_row(plot_prop, plot_row);
    delta
        .write_palette(
            0,
            &[
                PaletteEntry {
                    rgba: [0.0, 0.0, 0.0, 0.0],
                },
                PaletteEntry {
                    rgba: [1.0, 0.0, 0.0, 1.0],
                },
                PaletteEntry {
                    rgba: [0.0, 1.0, 0.0, 1.0],
                },
                PaletteEntry {
                    rgba: [0.0, 0.0, 1.0, 1.0],
                },
            ],
        )
        .expect("palette fits");
    let top: Vec<[f32; 2]> = (0..=SIZE).map(|x| [x as f32, 12.0]).collect();
    let bot: Vec<[f32; 2]> = (0..=SIZE).map(|x| [x as f32, 52.0]).collect();
    delta
        .write_range(range(0), plot_prop, 0.0, &top, false)
        .expect("range 0 fits");
    delta
        .write_range(range(1), plot_prop, 0.0, &bot, false)
        .expect("range 1 fits");
    RowIndex::new(1).expect("row 1")
}

fn push_series_in(
    delta: &mut FrameDelta,
    index: u32,
    layer: Layer,
    range_index: u32,
    paint: Paint,
    plot: RowIndex,
) {
    let chunks = ((SIZE as f32 + 1.0) / 16.0).ceil() as u32;
    let records: Vec<SeriesDrawRec> = (0..chunks)
        .map(|chunk| SeriesDrawRec::line(range_index, chunk, paint, 4.0, plot))
        .collect();
    let flags = records
        .iter()
        .fold(u8::MAX, |flags, draw| flags & draw.run_class());
    let mut seg = delta.begin_segment(SegmentHeader {
        id: SegmentId::new(index, 0).expect("small index"),
        layer,
        root_row: RowIndex::ZERO,
        order_key: u64::from(index),
        clip_group: 0,
    });
    seg.push_with_bounds_flagged(&records, BOX, 2.0, flags)
        .expect("one row");
    seg.finish();
}

/// A single retained pass switching `Series (3 groups) -> Quad (2 groups) ->
/// Series (3 groups)` preserves and rebinds `SERIES_GROUP` across layout
/// transitions so every item inks its own pixels.
#[test]
fn interleaved_series_quad_series_draws_every_item_in_one_pass() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let mut delta = FrameDelta::new();
    let plot = interleaved_setup(&mut delta);
    push_series_in(&mut delta, 0, Layer::Base, 0, Paint::slot(1), plot);
    let mut mid = delta.begin_segment(header(1));
    mid.push(&[QuadRec::new(
        [16.0, 26.0, 48.0, 38.0],
        Paint::slot(3),
        RowIndex::ZERO,
    )]);
    mid.finish();
    push_series_in(&mut delta, 2, Layer::Base, 1, Paint::slot(2), plot);

    window.apply(&delta);
    let switches_before = window.counters().encode.group_switches;
    window.render_full(&target);
    let switches = window.counters().encode.group_switches - switches_before;
    assert!(
        switches >= 2,
        "expected 3 -> 2 -> 3 layout switches in one pass, got {switches}"
    );
    let img = common::read_image(&shared, &target);
    let top = img.get_pixel(32, 12).0;
    let mid_px = img.get_pixel(32, 32).0;
    let bot = img.get_pixel(32, 52).0;
    assert!(
        top[0] > 200 && top[1] < 10 && top[2] < 10 && top[3] > 200,
        "first series line should be red: {top:?}"
    );
    assert!(
        mid_px[2] > 200 && mid_px[0] < 10 && mid_px[1] < 10 && mid_px[3] > 200,
        "middle quad should be blue: {mid_px:?}"
    );
    assert!(
        bot[1] > 200 && bot[0] < 10 && bot[2] < 10 && bot[3] > 200,
        "second series line after 3 -> 2 -> 3 switch should be green: {bot:?}"
    );
}

/// An overlay-band pass switching `Series -> Emitter -> Series` resets
/// `Bound::series` on the emitter pipeline so the trailing series rebinds
/// `SERIES_GROUP` and draws its pixels cleanly after the emitter.
#[test]
fn overlay_band_series_emitter_series_rebinds_series_group_after_emitter() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let start_ns = 1_000_000_000u64;
    let eval_ns = start_ns + 100_000_000;
    let mut delta = FrameDelta::new();
    delta.target = PresentTime { host_ns: eval_ns };
    let plot = interleaved_setup(&mut delta);
    push_series_in(&mut delta, 0, Layer::Overlay, 0, Paint::slot(1), plot);
    let mut emit_seg = delta.begin_segment(SegmentHeader {
        id: SegmentId::new(1, 0).expect("small index"),
        layer: Layer::Overlay,
        root_row: RowIndex::ZERO,
        order_key: 1,
        clip_group: 0,
    });
    emit_seg.push(&[EmitterRec::ring(RingSpec {
        anchor: [32.0, 32.0],
        from_r: 4.0,
        to_r: 12.0,
        width: [6.0, 6.0],
        ease: EmitterCurve::Linear,
        fade: EmitterCurve::Linear,
        palette_slot: 3,
        blend: EmitterBlend::Over,
        start_ns,
        life_ms: 500,
        row: RowIndex::ZERO,
    })
    .with_alpha(255)]);
    emit_seg.finish();
    push_series_in(&mut delta, 2, Layer::Overlay, 1, Paint::slot(2), plot);

    window.apply(&delta);
    window.render_full(&target);
    assert!(
        window.has_band() && window.has_band_emitters(),
        "overlay band holds series and emitter"
    );
    let img = common::read_composited(&shared, &mut window, &target);
    let top = img.get_pixel(32, 12).0;
    let bot = img.get_pixel(32, 52).0;
    let blue_emitter_pixels = (20..44)
        .flat_map(|y| (20..44).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let p = img.get_pixel(x, y).0;
            p[2] > 100 && p[0] < 10 && p[1] < 10
        })
        .count();
    assert!(
        top[0] > 200 && top[1] < 10 && top[2] < 10 && top[3] > 200,
        "first overlay series should be red: {top:?}"
    );
    assert!(
        blue_emitter_pixels > 20,
        "middle overlay emitter should draw blue pixels: {blue_emitter_pixels}"
    );
    assert!(
        bot[1] > 200 && bot[0] < 10 && bot[2] < 10 && bot[3] > 200,
        "second overlay series after emitter should be green: {bot:?}"
    );
}
