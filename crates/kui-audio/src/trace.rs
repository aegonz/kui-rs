//! Lock-free 64-entry seqlock trace ring of the most recently placed voices
//! (MT-D5 §2.3).
//!
//! The IO thread is the sole writer; each slot carries its own sequence lock
//! and atomic payload fields so concurrent readers on control or app threads
//! never cause a data race and the IO thread never blocks or allocates.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering, fence};

use kui_types::sound::{Sound, SoundBank, Source};

/// Number of trace entries retained in the ring (MT-D5 §2.3).
pub const TRACE_CAPACITY: usize = 64;

/// One placed-voice trace record returned by [`crate::Audio::trace`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceTrace {
    /// Monotonic 1-based placement sequence number (0 = unused entry).
    pub seq: u64,
    /// Sound that was placed (`Some` for every populated entry).
    pub sound: Option<Sound>,
    /// Source of the placed voice (`Feel` or `App`).
    pub source: Source,
    /// Whether the command came from `cue_at_ns` (`true`) or `play`/`play_at`/`start_loop`.
    pub staged: bool,
    /// Requested start time in stamp-domain ns (0 = now).
    pub at_ns: u64,
    /// Callback entry timestamp in stamp-domain ns.
    pub entry_ns: u64,
    /// Buffer audible timestamp (`buf_hw_ns + out_latency_ns`) in stamp-domain ns.
    pub audible_ns: u64,
    /// Buffer hardware timestamp (`buf_hw_ns`) in stamp-domain ns.
    pub buf_hw_ns: u64,
    /// Lateness in ns (`audible_ns - at_ns` when past and non-zero, else 0).
    pub late_ns: u64,
}

impl Default for VoiceTrace {
    fn default() -> Self {
        Self {
            seq: 0,
            sound: None,
            source: Source::Feel,
            staged: false,
            at_ns: 0,
            entry_ns: 0,
            audible_ns: 0,
            buf_hw_ns: 0,
            late_ns: 0,
        }
    }
}

struct TraceSlot {
    /// Seqlock counter: even = stable, odd = write in progress.
    lock: AtomicU64,
    seq: AtomicU64,
    bank: AtomicPtr<SoundBank>,
    /// Low 16 bits = clip slot, bit 16 = source (`1 = App`), bit 17 = staged.
    meta: AtomicU32,
    at_ns: AtomicU64,
    entry_ns: AtomicU64,
    audible_ns: AtomicU64,
    buf_hw_ns: AtomicU64,
    late_ns: AtomicU64,
}

impl TraceSlot {
    fn new() -> Self {
        Self {
            lock: AtomicU64::new(0),
            seq: AtomicU64::new(0),
            bank: AtomicPtr::new(core::ptr::null_mut()),
            meta: AtomicU32::new(0),
            at_ns: AtomicU64::new(0),
            entry_ns: AtomicU64::new(0),
            audible_ns: AtomicU64::new(0),
            buf_hw_ns: AtomicU64::new(0),
            late_ns: AtomicU64::new(0),
        }
    }
}

/// 64-slot seqlock ring of recently placed voices.
pub(crate) struct TraceRing {
    write_seq: AtomicU64,
    slots: [TraceSlot; TRACE_CAPACITY],
}

impl TraceRing {
    pub(crate) fn new() -> Self {
        Self {
            write_seq: AtomicU64::new(0),
            slots: core::array::from_fn(|_| TraceSlot::new()),
        }
    }

    /// Records one placed voice on the IO thread (wait-free, zero allocations).
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn record(
        &self,
        bank: &'static SoundBank,
        clip_slot: u16,
        source: Source,
        staged: bool,
        at_ns: u64,
        entry_ns: u64,
        audible_ns: u64,
        buf_hw_ns: u64,
        late_ns: u64,
    ) {
        let next_seq = self.write_seq.load(Ordering::Relaxed).wrapping_add(1);
        let idx = ((next_seq - 1) as usize) & (TRACE_CAPACITY - 1);
        let Some(slot) = self.slots.get(idx) else {
            return;
        };
        let s = slot.lock.load(Ordering::Relaxed);
        slot.lock.store(s.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);

        let meta = u32::from(clip_slot)
            | (u32::from(source as u8) << 16)
            | (if staged { 1u32 << 17 } else { 0 });
        slot.seq.store(next_seq, Ordering::Relaxed);
        slot.bank
            .store(core::ptr::from_ref(bank).cast_mut(), Ordering::Relaxed);
        slot.meta.store(meta, Ordering::Relaxed);
        slot.at_ns.store(at_ns, Ordering::Relaxed);
        slot.entry_ns.store(entry_ns, Ordering::Relaxed);
        slot.audible_ns.store(audible_ns, Ordering::Relaxed);
        slot.buf_hw_ns.store(buf_hw_ns, Ordering::Relaxed);
        slot.late_ns.store(late_ns, Ordering::Relaxed);

        slot.lock.store(s.wrapping_add(2), Ordering::Release);
        self.write_seq.store(next_seq, Ordering::Release);
    }

    /// Reads a consistent snapshot of up to 64 placed voices into `out`,
    /// ordered by ascending `seq`, and returns the number of entries written.
    pub(crate) fn snapshot(&self, out: &mut [VoiceTrace; TRACE_CAPACITY]) -> usize {
        let mut count = 0usize;
        for slot in &self.slots {
            if let Some(entry) = read_slot(slot)
                && let Some(dst) = out.get_mut(count)
            {
                *dst = entry;
                count += 1;
            }
        }
        // Insertion sort by ascending `seq` (<= 64 elements, zero allocation).
        let mut i = 1usize;
        while i < count {
            let mut j = i;
            while j > 0 {
                let prev_seq = out.get(j - 1).map_or(0, |e| e.seq);
                let cur_seq = out.get(j).map_or(0, |e| e.seq);
                if prev_seq > cur_seq {
                    out.swap(j - 1, j);
                    j -= 1;
                } else {
                    break;
                }
            }
            i += 1;
        }
        count
    }
}

fn read_slot(slot: &TraceSlot) -> Option<VoiceTrace> {
    for _ in 0..8 {
        let s1 = slot.lock.load(Ordering::Acquire);
        if (s1 & 1) != 0 {
            core::hint::spin_loop();
            continue;
        }
        let seq = slot.seq.load(Ordering::Relaxed);
        if seq == 0 {
            return None;
        }
        let bank_ptr = slot.bank.load(Ordering::Relaxed);
        let meta = slot.meta.load(Ordering::Relaxed);
        let at_ns = slot.at_ns.load(Ordering::Relaxed);
        let entry_ns = slot.entry_ns.load(Ordering::Relaxed);
        let audible_ns = slot.audible_ns.load(Ordering::Relaxed);
        let buf_hw_ns = slot.buf_hw_ns.load(Ordering::Relaxed);
        let late_ns = slot.late_ns.load(Ordering::Relaxed);

        fence(Ordering::Acquire);
        let s2 = slot.lock.load(Ordering::Relaxed);
        if s1 != s2 {
            continue;
        }
        if bank_ptr.is_null() {
            return None;
        }
        let clip_slot = (meta & 0xFFFF) as u16;
        let source = if ((meta >> 16) & 1) == 0 {
            Source::Feel
        } else {
            Source::App
        };
        let staged = ((meta >> 17) & 1) != 0;
        // SAFETY: Every non-null pointer stored in `TraceSlot::bank` came from
        // a `&'static SoundBank` and `s1 == s2` confirms a consistent snapshot
        // of `(bank_ptr, clip_slot)` where `clip_slot` was already validated
        // against `bank.clips.len()`.
        #[allow(unsafe_code)]
        let bank_ref: &'static SoundBank = unsafe { &*bank_ptr.cast_const() };
        let sound =
            ((clip_slot as usize) < bank_ref.clips.len()).then(|| Sound::new(bank_ref, clip_slot));
        return Some(VoiceTrace {
            seq,
            sound,
            source,
            staged,
            at_ns,
            entry_ns,
            audible_ns,
            buf_hw_ns,
            late_ns,
        });
    }
    None
}
