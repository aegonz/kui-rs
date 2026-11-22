//! KUI patch (`KUI-PATCH.md`, change 2): the Metal command buffer that a
//! submit's own commands end in, for the thread that submitted.
//!
//! wgpu-hal 30 keeps a finished Metal command buffer's handle private, and a
//! Metal submit ends in buffers wgpu-core adds itself (the empty
//! "(wgpu internal) Present" barrier, which wgpu-hal relabels "Signal" and
//! hangs its fence on). So each [`crate::command::InnerCommandEncoder`]
//! notes the raw buffer it last appends to the end of its list, read from
//! the open encoder just before it closes ([`recording`]), and
//! `Queue::submit` keeps the note of its last command buffer that has one,
//! taken before the transit buffer joins. After a successful submit the note
//! is kept for the submitting thread if that thread armed itself with
//! [`arm_frame_end`]; [`take_frame_end`] hands it over. KUI reads its
//! `GPUEndTime` as the frame's GPU end, with no sentinel of its own.
//!
//! Each note costs a downcast, a retain and the previous note's release; a
//! submit on a thread that is not armed drops its note.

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
/// that its `Queue::submit` calls from now on end in (the newest submit
/// wins). Drops a buffer an earlier armed submit left untaken.
pub fn arm_frame_end() {
    ARMED.set(true);
    drop(LAST.take());
}

/// The Metal command buffer this thread's newest submit since
/// [`arm_frame_end`] ended in, and disarm. `None` when no submit ran on this
/// thread since, or the newest one failed or noted no Metal command buffer
/// (its command buffers recorded nothing, or the backend is not Metal); a
/// caller then needs a sentinel of its own, never an older submit's buffer.
pub fn take_frame_end() -> Option<FrameEnd> {
    ARMED.set(false);
    LAST.take()
}

/// A successful submit's last noted buffer: kept while this thread is
/// armed, else dropped. A submit with no note clears an older one, so a
/// later submit's work (its pending writes, say) is never read as ended by
/// an earlier submit's buffer.
pub(crate) fn record(end: Option<Noted>) {
    if ARMED.get() {
        LAST.set(end.map(|Noted(buffer)| buffer));
    }
}
