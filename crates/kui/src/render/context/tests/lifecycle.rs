use super::super::*;

#[test]
fn test_render_context_new() {
    let ctx = RenderContext::new();
    assert!(ctx.is_empty());
    assert_eq!(ctx.len(), 0);
}

#[test]
fn test_render_context_with_capacity() {
    let ctx = RenderContext::with_capacity(100);
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_default() {
    let ctx = RenderContext::default();
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_clear_tracks_highwater() {
    let mut ctx = RenderContext::with_capacity(64);
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::BLUE);
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE);

    assert_eq!(ctx.len(), 3);
    ctx.clear();
    assert!(ctx.is_empty());
    assert_eq!(ctx.primitive_highwater(), 3);

    // Subsequent clear keeps the recorded high-water until the window expires.
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    ctx.clear();
    assert_eq!(ctx.primitive_highwater(), 3);
}

#[test]
fn test_render_context_shrink_primitive_buffer_keeps_capacity_above_threshold() {
    let mut buffer: Vec<Primitive> = Vec::with_capacity(64);
    // Highwater 32 / capacity 64 = 50% — above the 25% (=16) threshold, no shrink.
    RenderContext::shrink_primitive_buffer(&mut buffer, 32, 0);
    assert_eq!(buffer.capacity(), 64);
}

#[test]
fn test_render_context_shrink_primitive_buffer_reclaims_when_idle() {
    let mut buffer: Vec<Primitive> = Vec::with_capacity(1024);
    RenderContext::shrink_primitive_buffer(&mut buffer, 50, 0);
    // Capacity ≈ 2 * highwater = 100 (Vec may round up).
    assert!(buffer.capacity() >= 100);
    assert!(buffer.capacity() < 1024);
}

#[test]
fn test_render_context_shrink_primitive_buffer_respects_floor() {
    let mut buffer: Vec<Primitive> = Vec::with_capacity(8192);
    RenderContext::shrink_primitive_buffer(&mut buffer, 0, 256);
    assert!(buffer.capacity() >= 256);
    assert!(buffer.capacity() < 8192);
}

/// Audit C-017: `take_recording_into` must hand the recorded stream to
/// the snapshot by moving the buffers — zero allocations, contents
/// verbatim, pointer-identical — and leave the context recording-ready:
/// the swapped-in shell buffers feed the next `clear()`'s `Group`
/// children reclaim, so steady-state recording stays zero-alloc with
/// the buffers circulating through snapshot shells instead of staying
/// resident in the context.
#[test]
fn c017_take_recording_into_moves_the_stream_and_keeps_the_pool_fed() {
    use crate::alloc_counter::AllocSnapshot;
    use crate::render::FrameSnapshot;

    let clip = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
    let rect = Rect::from_xywh(0.0, 0.0, 1.0, 1.0);
    let mut ctx = RenderContext::new();

    fn record(ctx: &mut RenderContext, clip: Rect, rect: Rect) {
        ctx.clear();
        ctx.fill_rect(rect, Color::RED);
        ctx.push_clip(clip);
        for _ in 0..8 {
            ctx.fill_rect(rect, Color::BLUE);
        }
        ctx.pop_clip();
    }

    // Two shells in rotation (mirroring the mailbox pool). Warm up
    // until every buffer in the rotation has hosted a recording:
    // capacities established, clip scratch pool fed by reclaims of
    // real swapped-in content.
    let mut shells = [
        FrameSnapshot::from_recording(vec![], vec![], vec![], None),
        FrameSnapshot::from_recording(vec![], vec![], vec![], None),
    ];
    record(&mut ctx, clip, rect);
    for i in 0..6 {
        ctx.take_recording_into(&mut shells[i % 2]);
        record(&mut ctx, clip, rect);
    }
    let [mut shell_a, _shell_b] = shells;

    // Comparison copies, taken outside the measured window.
    let expected_primitives = ctx.primitives().to_vec();
    let expected_ids = ctx.recorded_primitives().ids().to_vec();
    let recording_ptr = ctx.primitives().as_ptr();

    let before = AllocSnapshot::current_thread();
    ctx.take_recording_into(&mut shell_a);
    let handoff = AllocSnapshot::current_thread().delta_since(before);
    assert_eq!(
        handoff.allocs, 0,
        "the stream handoff must not allocate (audit C-017)"
    );
    assert_eq!(
        shell_a.primitives.as_ptr(),
        recording_ptr,
        "the snapshot must take the recording buffer itself"
    );
    assert_eq!(shell_a.primitives, expected_primitives);
    assert_eq!(shell_a.primitive_ids, expected_ids);

    // The context now holds shell_a's spent buffers. The next frame's
    // `clear()` must drop that old content and reclaim its Group
    // children into the clip scratch pool — the whole re-record stays
    // zero-alloc, proving the C7 steady state survives the swap.
    let before = AllocSnapshot::current_thread();
    record(&mut ctx, clip, rect);
    let rerecord = AllocSnapshot::current_thread().delta_since(before);
    assert_eq!(
        rerecord.allocs, 0,
        "re-recording into the swapped-in shell buffers must stay zero-alloc"
    );
}
