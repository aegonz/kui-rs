//! KUI patch (`KUI-PATCH.md`, change 2): every Metal command buffer that a
//! submit's own commands were recorded in, for the thread that submitted.
//!
//! wgpu-hal 31 keeps a finished Metal command buffer's handle private, and a
//! Metal submit adds buffers wgpu-core makes itself (the "(wgpu internal)
//! Transit" buffer in front, and after a drawable's frame the
//! "(wgpu internal) Finalize" buffer, which holds the transition to PRESENT
//! (a no-op on Metal) and any discarded depth slice's clear, and which
//! wgpu-hal relabels "Signal" and hangs its fence on). So each
//! [`crate::command::InnerCommandEncoder`]
//! notes, read from the open encoder just before it closes ([`note`]), the
//! raw buffers it records: each pass's, each run of commands outside a
//! pass, each deferred query resolve. Not noted: a pass's "Pre Pass"
//! transitions buffer, whose work (discard fix-ups, query resets,
//! indirect-draw validation, and in wgpu 31 Metal's indirect-command-buffer
//! generation for indirect multi-draws, which KUI does not use: re-check
//! this before it does; transitions are no-ops on Metal) its pass waits
//! for through Metal's hazard tracking, and which, when empty, Metal
//! stamps when it retires it, up to about 300 µs after the frame's last
//! pass (measured). A submit takes the notes of each of its command buffers
//! before the transit buffer joins, after which the encoder notes nothing
//! more. After a successful submit, the notes are added to the submitting
//! thread's set if that thread armed itself with [`arm_frame_end`];
//! [`take_frame_ends`] hands the set over. KUI reads the latest
//! `GPUEndTime` among them as the frame's GPU end, with no sentinel of its
//! own: no work the frame recorded ends later, whatever Metal overlaps.
//!
//! Each note costs a downcast, a retain and a push; the release follows
//! when the notes drop. Every Metal encoder pays it, armed or not: a submit
//! on a thread that is not armed drops its notes. An encoder holds its
//! notes boxed ([`NotesBox`]), so that every wgpu-core structure an encoder
//! moves through grows by one pointer, not by the notes' inline room: held
//! inline, six such copies a frame cost KUI's render rows 288 bytes a
//! frame. The boxes come from the creating thread's spares ([`notes_box`])
//! and go back to the submitting thread's ([`spare`]), so a thread that
//! creates and submits its encoders allocates none in a steady frame.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::MTLCommandBuffer;
use smallvec::SmallVec;

/// A retained Metal command buffer.
pub type FrameEnd = Retained<ProtocolObject<dyn MTLCommandBuffer>>;

/// A noted command buffer, held by an encoder until its submit.
///
/// `InnerCommandEncoder` must be `Send + Sync`, which a bare
/// `Retained<ProtocolObject<dyn MTLCommandBuffer>>` is not.
pub(crate) struct Noted(FrameEnd);

// SAFETY: the buffer is only retained, moved with its encoder and released;
// Metal command buffers may be released on any thread, and wgpu-hal asserts
// the same for the encoder and command buffer that hold the same handle
// (`unsafe impl Send/Sync for metal::CommandEncoder` and `CommandBuffer`).
unsafe impl Send for Noted {}
// SAFETY: as above; `Noted` has no method, so no `&self` reaches the
// buffer.
unsafe impl Sync for Noted {}

/// One command buffer's notes, in the order its encoder closed them.
pub(crate) type Notes = SmallVec<[Noted; 4]>;

/// An encoder's notes, boxed (see the module docs).
pub(crate) type NotesBox = Box<Notes>;

/// The most emptied boxes a thread keeps for its next encoders.
const SPARES: usize = 8;

std::thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static ENDS: RefCell<Vec<FrameEnd>> = const { RefCell::new(Vec::new()) };
    static SPARE: RefCell<Vec<NotesBox>> = const { RefCell::new(Vec::new()) };
}

/// An empty notes box for a new encoder: one this thread handed back
/// ([`spare`]), else a new one.
pub(crate) fn notes_box() -> NotesBox {
    SPARE
        .try_with(|spare| spare.borrow_mut().pop())
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Hand `notes` back, emptied (its buffers released, its room kept), for
/// this thread's next encoder; dropped when the thread keeps [`SPARES`].
pub(crate) fn spare(mut notes: NotesBox) {
    notes.clear();
    let _ = SPARE.try_with(|spare| {
        let mut spare = spare.borrow_mut();
        if spare.len() < SPARES {
            if spare.capacity() == 0 {
                spare.reserve_exact(SPARES);
            }
            spare.push(notes);
        }
    });
}

/// Note the Metal command buffer `encoder` is recording into, retained,
/// when `notes` still takes notes (`None` after the submit took them) and
/// the encoder is Metal's and records into one.
pub(crate) fn note(notes: &mut Option<NotesBox>, encoder: &dyn hal::DynCommandEncoder) {
    let Some(notes) = notes else {
        return;
    };
    if let Some(buffer) = encoder
        .as_any()
        .downcast_ref::<hal::metal::CommandEncoder>()
        .and_then(hal::metal::CommandEncoder::raw_command_buffer)
    {
        notes.push(Noted(objc2::Message::retain(buffer)));
    }
}

/// Collect, for this thread's next [`take_frame_ends`], every Metal command
/// buffer that its `Queue::submit` calls from now on record (all of them,
/// a submit run inside another's callbacks included). Drops the set an
/// earlier armed run left untaken.
pub fn arm_frame_end() {
    ARMED.set(true);
    ENDS.with_borrow_mut(Vec::clear);
}

/// Disarm, and swap the set this thread collected since [`arm_frame_end`]
/// into `into` (cleared first; the thread keeps `into`'s old allocation for
/// its next set, so a caller that hands back the vectors it took allocates
/// nothing). Empty when no submit on this thread succeeded since, or none
/// recorded a Metal command buffer (they recorded nothing, or the backend
/// is not Metal): the caller then knows nothing of the frame's end.
pub fn take_frame_ends(into: &mut Vec<FrameEnd>) {
    ARMED.set(false);
    into.clear();
    ENDS.with_borrow_mut(|ends| core::mem::swap(ends, into));
}

/// A successful submit's notes: added to this thread's set while it is
/// armed, else dropped.
pub(crate) fn record(notes: &mut Notes) {
    if ARMED.get() {
        ENDS.with_borrow_mut(|ends| ends.extend(notes.drain(..).map(|Noted(buffer)| buffer)));
    }
}
