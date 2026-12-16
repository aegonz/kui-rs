//! The completion check: a write never lands in a frame the GPU is still
//! running, polling never loses the device, and a lost device stops writes.
//! Needs the Metal adapter; never skipped.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::{Mirror, busy_pass, root_row};
use kui_records::{FrameDelta, Paint, QuadRec, RowIndex, SegmentId, flags};
use kui_render::{DeviceOptions, RetainedTarget};
use kui_types::Color;

/// The target's side. Each busy pass covers the target: at 512² and
/// [`BUSY_ITERATIONS`] it runs about 37 ms on an idle GPU (1024² ran about
/// 150 ms, long enough to hold other processes' GPU work behind it). Each
/// test's order proof stands whatever the pass's length: a try counts only
/// when its pass was still running after the check it proves
/// ([`common::running`], or the unreported loss), so a shorter pass can
/// make a try say nothing, never pass a wrong one.
const SIZE: u32 = 512;
/// Enough spinning that frame n is still running when frame n+1 starts.
const BUSY_ITERATIONS: u32 = 20_000;

/// One segment holding one quad over the whole target, snapped so that its
/// edges are hard and every pixel is its colour.
fn one_quad(color: Color) -> Mirror {
    Mirror {
        segments: vec![vec![
            QuadRec::new(
                [0.0, 0.0, SIZE as f32, SIZE as f32],
                Paint::Literal(color),
                RowIndex::ZERO,
            )
            .with_common_flags(flags::SNAP),
        ]],
        keys: vec![0],
        palette: Vec::new(),
        root: root_row(1.0, 0.0, 0.0),
    }
}

/// Whether every pixel is `color`; the target's bytes are B, G, R, A.
fn all_pixels(pixels: &[u8], color: Color) -> bool {
    pixels
        .chunks(4)
        .all(|p| p == [color.b, color.g, color.r, color.a])
}

#[test]
fn fence_blocks_in_place_write_when_gpu_busy() {
    common::busy_group();
    common::until_busy(fence_blocks_once);
}

/// One try of [`fence_blocks_in_place_write_when_gpu_busy`]: `None` when the
/// busy pass had ended by its check.
fn fence_blocks_once() -> Option<()> {
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let old = Color::rgb(220, 20, 60);
    let new = Color::rgb(10, 200, 120);
    window.apply(&one_quad(old).full());
    window.render_full(&target);
    assert!(
        all_pixels(&target.read_pixels(&shared), old),
        "the first frame draws"
    );

    // Frame n: a busy pass in a submission of its own, then the quad
    // behind it; a copy of what frame n drew is queued right behind that.
    assert!(
        window.begin_frame(),
        "the GPU is idle: frame n writes in place"
    );
    let lead = common::lead_busy(&shared, &busy, &target);
    window.render_full(&target);
    let frame_n = target.copy_out(&shared);

    // Frame n+1 rewrites the quad while frame n is still on the GPU.
    let mut delta = FrameDelta::new();
    one_quad(new).write_segment(&mut delta, 0);
    let report = window.apply(&delta);
    if !common::running(&shared, &lead) {
        return None;
    }
    window.render_full(&target);

    assert!(
        all_pixels(&frame_n.read(&shared), old),
        "frame n drew the new bytes: a write landed in a running frame"
    );
    assert!(
        !report.in_place,
        "frame n was still running, so the rewrite was staged"
    );
    assert_eq!(window.counters().upload.frames_staged, 1);
    assert!(
        all_pixels(&target.read_pixels(&shared), new),
        "the staged copy landed"
    );

    // Once the GPU is idle the next rewrite is in place again.
    let mut delta = FrameDelta::new();
    one_quad(old).write_segment(&mut delta, 0);
    assert!(window.apply(&delta).in_place);
    window.render_full(&target);
    assert!(all_pixels(&target.read_pixels(&shared), old));
    assert_eq!(window.counters().upload.frames_staged, 1);
    Some(())
}

#[test]
fn poll_zero_never_loses_device() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, 64, 64);
    window.apply(&one_quad(Color::rgb(1, 2, 3)).full());
    let stop = Arc::new(AtomicBool::new(false));
    let submitted = Arc::new(AtomicU64::new(0));
    // A second window on its own thread, submitting back to back and
    // waiting for its own frame now and then, so the queue drains often.
    let second = {
        let shared = Arc::clone(&shared);
        let stop = Arc::clone(&stop);
        let submitted = Arc::clone(&submitted);
        std::thread::spawn(move || {
            let (mut window, target) = common::window(&shared, 64, 64);
            window.apply(&one_quad(Color::rgb(4, 5, 6)).full());
            let mut frames = 0u64;
            while !stop.load(Ordering::Relaxed) {
                window.render_full(&target);
                frames += 1;
                submitted.store(frames, Ordering::Relaxed);
                if frames.is_multiple_of(4) {
                    drop(target.read_pixels(&shared));
                }
            }
            (frames, window.counters().upload.poll_errors)
        })
    };
    // 10^5 real zero-timeout polls, while the second window submits at
    // least 10^3 frames: a check that already knows its frame is done makes
    // no poll, so a new frame goes out as soon as one completes.
    const POLLS: u64 = 100_000;
    const SECOND_FRAMES: u64 = 1_000;
    let deadline = Instant::now() + Duration::from_mins(2);
    let mut done = 0u64;
    while (window.counters().upload.polls < POLLS
        || submitted.load(Ordering::Relaxed) < SECOND_FRAMES)
        && !second.is_finished()
        && Instant::now() < deadline
    {
        if window.poll_completion() {
            done += 1;
            window.render_full(&target);
        }
    }
    stop.store(true, Ordering::Relaxed);
    let (frames, second_errors) = second.join().expect("the second window runs");
    assert!(!shared.is_lost(), "a zero-timeout poll lost the device");
    assert_eq!(
        (window.counters().upload.poll_errors, second_errors),
        (0, 0)
    );
    assert!(
        frames >= SECOND_FRAMES,
        "the second window submitted {frames} frames"
    );
    let polls = window.counters().upload.polls;
    assert!(polls >= POLLS, "{polls} real polls in the time allowed");
    assert!(done > 0, "some polls saw the window's frame complete");
}

#[test]
fn device_lost_stops_writes() {
    // Its own device: destroying the shared one would end the other tests.
    let shared = common::device(&DeviceOptions::default());
    let (mut window, target) = common::window(&shared, 64, 64);
    let mirror = one_quad(Color::rgb(9, 9, 9));
    window.apply(&mirror.full());
    window.render_full(&target);
    let refused = window.counters().upload.writes_refused;
    // The loss lands, and the lost callback runs, once the queue drains:
    // the same flag a driver-side loss sets.
    shared.device().destroy();
    let _ = shared.poll(wgpu::PollType::wait_indefinitely());
    assert!(shared.is_lost(), "destroying the device reports its loss");
    let mut delta = FrameDelta::new();
    mirror.write_segment(&mut delta, 0);
    window.apply(&delta);
    let report = window.render_full(&target);
    assert!(report.device_lost, "nothing is submitted on a lost device");
    assert!(
        window.counters().upload.writes_refused > refused,
        "the rewrite was refused, not written through a dead pointer"
    );
}

/// A device destroyed while a frame still runs, before any poll has
/// reported the loss (wgpu runs the lost callback for a destroyed device
/// only once a poll finds its queue empty): the next frame's submit is
/// refused, wgpu 31's `None`, and that frame reports the loss itself. Its
/// staged copies number no submission, and the next frame takes the lost
/// path.
#[test]
fn a_frame_refused_by_an_unreported_destroy_reports_the_loss() {
    common::busy_group();
    common::until_busy(a_frame_refused_once);
}

/// One try of [`a_frame_refused_by_an_unreported_destroy_reports_the_loss`]:
/// `None` when the busy pass had ended by its check.
fn a_frame_refused_once() -> Option<()> {
    // Its own device: destroying the shared one would end the other tests.
    let shared = common::device(&DeviceOptions::default());
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    window.apply(&one_quad(Color::rgb(220, 20, 60)).full());
    window.render_full(&target);
    drop(target.read_pixels(&shared));
    window.render_full_after(&target, |encoder| busy_pass(encoder, &busy, &target));
    let numbered = window.last_submission();
    shared.device().destroy();
    assert!(!shared.is_lost(), "no poll has reported the loss yet");

    // The busy frame still runs, so the rewrite is staged. Had the busy
    // frame ended first (the test thread stopped meanwhile), the apply's
    // poll would have found the queue empty and reported the loss: such a
    // try says nothing.
    let mut delta = FrameDelta::new();
    one_quad(Color::rgb(10, 200, 120)).write_segment(&mut delta, 0);
    let applied = window.apply(&delta);
    if shared.is_lost() {
        return None;
    }
    assert!(!applied.in_place, "the rewrite is staged");
    let report = window.render_full(&target);
    assert!(
        report.device_lost,
        "the refused submit reports the loss: {report:?}"
    );
    assert!(shared.is_lost(), "the refused submit sets the lost flag");
    assert_eq!(
        window.last_submission(),
        numbered,
        "the refused frame numbered no submission"
    );
    assert_eq!(window.counters().upload.frames_staged, 1);
    let next = window.render_full(&target);
    assert!(next.device_lost, "the next frame is lost too: {next:?}");
    Some(())
}

/// A square from `from` to `to` of the target's side, both ways.
fn span(from: f32, to: f32) -> [f32; 4] {
    let side = SIZE as f32;
    [from * side, from * side, to * side, to * side]
}

/// Two overlapping translucent quads, segment 0 keyed `keys[0]` and
/// segment 1 `keys[1]`: which draws over the other is the order list.
fn two_quads(keys: [u64; 2]) -> Mirror {
    let quad = |rect, color| {
        vec![
            QuadRec::new(rect, Paint::Literal(color), RowIndex::ZERO)
                .with_common_flags(flags::SNAP),
        ]
    };
    Mirror {
        segments: vec![
            quad(span(0.1, 0.6), Color::rgba(220, 20, 60, 160)),
            quad(span(0.3, 0.8), Color::rgba(10, 200, 120, 160)),
        ],
        keys: keys.to_vec(),
        palette: Vec::new(),
        root: root_row(1.0, 0.0, 0.0),
    }
}

/// An order list rebuilt while the GPU still runs a frame reading each of
/// the other ring regions is staged into the oldest, never written in
/// place under the frame that reads it: with a busy pass holding the
/// first, four frames in a row swap the quads' order, each drawn into its
/// own target, and each target holds its own frame's order.
#[test]
fn order_list_never_lands_in_a_running_frame() {
    common::busy_group();
    common::until_busy(order_list_once);
}

/// One try of [`order_list_never_lands_in_a_running_frame`]: `None` when the
/// busy pass had ended by its check.
fn order_list_once() -> Option<()> {
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let orders = [[1, 0], [0, 1]];
    let expected: Vec<Vec<u8>> = orders
        .iter()
        .map(|&keys| {
            let (mut window, target) = common::window(&shared, SIZE, SIZE);
            window.apply(&two_quads(keys).full());
            window.render_full(&target);
            target.read_pixels(&shared)
        })
        .collect();
    // The positive control: the two orders differ.
    assert!(expected[0] != expected[1]);
    let (mut window, first) = common::window(&shared, SIZE, SIZE);
    window.apply(&two_quads(orders[0]).full());
    window.render_full(&first);
    assert_eq!(first.read_pixels(&shared), expected[0], "idle");
    let targets: Vec<RetainedTarget> = (0..4)
        .map(|_| RetainedTarget::new(&shared, SIZE, SIZE))
        .collect();
    let mut lead = None;
    for (frame, target) in targets.iter().enumerate() {
        let keys = orders[(frame + 1) % 2];
        let mut delta = FrameDelta::new();
        for (index, key) in keys.into_iter().enumerate() {
            delta.set_order_key(SegmentId::new(index as u32, 0).expect("small"), key);
        }
        window.apply(&delta);
        if frame == 0 {
            lead = Some(common::lead_busy(&shared, &busy, target));
        }
        let report = window.render_full(target);
        assert!(report.lists_built, "frame {frame}");
    }
    let staged = window.counters().encode.order_staged;
    if staged == 0 && !common::running(&shared, lead.as_ref().expect("frame 0's busy pass")) {
        return None;
    }
    for (frame, target) in targets.iter().enumerate() {
        assert!(
            target.read_pixels(&shared) == expected[(frame + 1) % 2],
            "frame {frame} drew another frame's order ({staged} staged)"
        );
    }
    assert!(staged > 0, "the fourth frame's list was staged");
    Some(())
}
