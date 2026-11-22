//! KUI patch (`KUI-PATCH.md`, change 2): the Metal command buffer that a
//! submit's own commands end in, for the thread that submitted.
//!
//! RECONSTRUCTED 2026-11-22 00:15 by a second F-249 build agent that had
//! overwritten this file by mistake (two agents were working in this
//! worktree at once). It matches the calls in `command/mod.rs`
//! (`recording`, `Noted`) and `device/queue.rs` (`record`) as they stood at
//! 00:14; check it against your own design before relying on it.

use core::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::MTLCommandBuffer;

/// A retained Metal command buffer.
pub type FrameEnd = Retained<ProtocolObject<dyn MTLCommandBuffer>>;

/// A noted command buffer, held by an encoder until its submit.
///
/// `InnerCommandEncoder` must be `Send + Sync`, which a bare
/// `Retained<ProtocolObject<dyn MTLCommandBuffer>>` is not.
#[derive(Debug)]
pub(crate) struct Noted(FrameEnd);

// SAFETY: the buffer is only retained, moved with its encoder and released;
// Metal command buffers may be released on any thread, and wgpu-hal asserts
// the same for the encoder and command buffer that hold the same handle
// (`unsafe impl Send/Sync for metal::CommandEncoder` and `CommandBuffer`).
unsafe impl Send for Noted {}
// SAFETY: as above; `Noted` exposes no method taking `&self`.
unsafe impl Sync for Noted {}

std::thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static LAST: RefCell<Option<FrameEnd>> = const { RefCell::new(None) };
}

/// The Metal command buffer `encoder` is recording into, retained; `None`
/// when it is not Metal's or records nothing.
pub(crate) fn recording(encoder: &dyn hal::DynCommandEncoder) -> Option<Noted> {
    encoder
        .as_any()
        .downcast_ref::<hal::metal::CommandEncoder>()
        .and_then(hal::metal::CommandEncoder::raw_command_buffer)
        .map(|buffer| Noted(objc2::Message::retain(buffer)))
}

/// Keep, for this thread's next [`take_frame_end`], the Metal command buffer
/// that its `Queue::submit` calls from now on end in (the newest wins).
pub fn arm_frame_end() {
    ARMED.set(true);
    drop(LAST.take());
}

/// The Metal command buffer this thread's newest submit since
/// [`arm_frame_end`] ended in, and disarm.
pub fn take_frame_end() -> Option<FrameEnd> {
    ARMED.set(false);
    LAST.take()
}

/// A submit's last noted buffer: kept while this thread is armed, else
/// dropped.
pub(crate) fn record(end: Option<Noted>) {
    if ARMED.get() {
        LAST.set(end.map(|Noted(buffer)| buffer));
    }
}
