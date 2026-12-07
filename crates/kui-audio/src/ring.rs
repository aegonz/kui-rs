//! Bounded lock-free MPSC command ring (Vyukov sequence-per-slot) and its
//! 24-byte [`Command`] payload (MT-D5 §2.4).
//!
//! Each slot is 32 bytes (an 8-byte sequence number plus a 24-byte command).
//! `head` and `tail` live on separate 128-byte cache lines (`CachePadded`).
//! Neither producers nor the IO consumer ever lock or allocate.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use kui_types::sound::Source;

use crate::sync::{AtomicU64, CachePadded, Ordering, UnsafeCell};

/// Maximum commands drained from the ring in one IO callback (MT-D5 §2.4).
pub(crate) const MAX_DRAIN_PER_CALLBACK: usize = 64;

/// Feel cues pushed while the output is not `Running` shed once ring occupancy
/// reaches this threshold, reserving the remaining slots for alerts (MT-D5 §2.4).
pub(crate) const FEEL_SHED_OCCUPANCY: u64 = 16;

/// Command kind packed into bits 0..2 of [`Command::flags`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CmdKind {
    Play = 0,
    Loop = 1,
    Warm = 2,
    /// Reserved for AU-4 (longer playback).
    Stream = 3,
}

const KIND_MASK: u8 = 0b0000_0011;
const STAGED_BIT: u8 = 0b0000_0100;
const SOURCE_SHIFT: u8 = 4;

/// 24-byte command sent from any producer thread to the IO callback.
///
/// Layout (MT-D5 §2.4):
/// - bytes 0..8: `at_ns` (0 = now, stamp domain)
/// - bytes 8..16: bank address (`&'static SoundBank` as `u64`)
/// - bytes 16..18: `slot` (`u16`)
/// - byte 18: `bank_index` in the callers' 16-entry bank table
/// - byte 19: `flags` — bits 0..2 kind, bit 2 staged, high 4 bits `Source`
/// - bytes 20..24: raw `LoopId` (`Loop` only)
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Command {
    pub(crate) at_ns: u64,
    pub(crate) bank_addr: u64,
    pub(crate) slot: u16,
    pub(crate) bank_index: u8,
    pub(crate) flags: u8,
    pub(crate) loop_id: u32,
}

const _: () = assert!(core::mem::size_of::<Command>() == 24);

impl Command {
    pub(crate) const EMPTY: Self = Self {
        at_ns: 0,
        bank_addr: 0,
        slot: 0,
        bank_index: 0,
        flags: 0,
        loop_id: 0,
    };

    #[inline]
    const fn pack_flags(kind: CmdKind, staged: bool, source: Source) -> u8 {
        (kind as u8) | (if staged { STAGED_BIT } else { 0 }) | ((source as u8) << SOURCE_SHIFT)
    }

    #[inline]
    pub(crate) const fn play(
        at_ns: u64,
        bank_addr: u64,
        slot: u16,
        bank_index: u8,
        staged: bool,
        source: Source,
    ) -> Self {
        Self {
            at_ns,
            bank_addr,
            slot,
            bank_index,
            flags: Self::pack_flags(CmdKind::Play, staged, source),
            loop_id: 0,
        }
    }

    #[inline]
    pub(crate) const fn start_loop(
        bank_addr: u64,
        slot: u16,
        bank_index: u8,
        loop_id: u32,
    ) -> Self {
        Self {
            at_ns: 0,
            bank_addr,
            slot,
            bank_index,
            flags: Self::pack_flags(CmdKind::Loop, false, Source::App),
            loop_id,
        }
    }

    #[inline]
    pub(crate) const fn warm() -> Self {
        Self {
            at_ns: 0,
            bank_addr: 0,
            slot: 0,
            bank_index: 0,
            flags: Self::pack_flags(CmdKind::Warm, false, Source::App),
            loop_id: 0,
        }
    }

    #[inline]
    pub(crate) const fn kind(self) -> CmdKind {
        match self.flags & KIND_MASK {
            0 => CmdKind::Play,
            1 => CmdKind::Loop,
            2 => CmdKind::Warm,
            _ => CmdKind::Stream,
        }
    }

    #[inline]
    pub(crate) const fn staged(self) -> bool {
        (self.flags & STAGED_BIT) != 0
    }

    #[inline]
    pub(crate) const fn source(self) -> Source {
        match self.flags >> SOURCE_SHIFT {
            0 => Source::Feel,
            _ => Source::App,
        }
    }
}

#[repr(C)]
struct Slot {
    seq: AtomicU64,
    cmd: UnsafeCell<Command>,
}

#[cfg(not(loom))]
const _: () = assert!(core::mem::size_of::<Slot>() == 32);

/// Bounded MPSC Vyukov ring with 128-byte padded head and tail indices.
pub(crate) struct Ring {
    tail: CachePadded<AtomicU64>,
    head: CachePadded<AtomicU64>,
    mask: u64,
    cap: u64,
    slots: Box<[Slot]>,
}

// SAFETY: Every slot's `UnsafeCell<Command>` is owned exclusively by the single
// producer that claimed `pos` (after observing `seq == pos` Acquire) until that
// producer publishes `seq = pos + 1` Release, and then exclusively by the single
// consumer (after observing `seq == pos + 1` Acquire) until it recycles the slot
// with `seq = pos + cap` Release. `Command` is `Copy` plain data (`Send`).
#[allow(unsafe_code)]
unsafe impl Send for Ring {}
// SAFETY: As above.
#[allow(unsafe_code)]
unsafe impl Sync for Ring {}

impl Ring {
    /// Creates a ring with power-of-two capacity `cap >= 2`.
    pub(crate) fn new(cap: u32) -> Self {
        debug_assert!(cap >= 2 && cap.is_power_of_two());
        let cap_usize = cap as usize;
        let mut slots = Vec::with_capacity(cap_usize);
        for i in 0..cap_usize {
            slots.push(Slot {
                seq: AtomicU64::new(i as u64),
                cmd: UnsafeCell::new(Command::EMPTY),
            });
        }
        Self {
            tail: CachePadded::new(AtomicU64::new(0)),
            head: CachePadded::new(AtomicU64::new(0)),
            mask: u64::from(cap - 1),
            cap: u64::from(cap),
            slots: slots.into_boxed_slice(),
        }
    }

    #[inline]
    fn slot(&self, pos: u64) -> Option<&Slot> {
        self.slots.get((pos & self.mask) as usize)
    }

    /// Approximate ring occupancy (`tail - head`), used for non-running feel
    /// shedding.
    #[inline]
    pub(crate) fn occupancy(&self) -> u64 {
        let tail = self.tail.0.load(Ordering::Relaxed);
        let head = self.head.0.load(Ordering::Relaxed);
        tail.saturating_sub(head)
    }

    /// Whether the head slot holds a published command ready for the consumer.
    ///
    /// Reads the head slot's sequence word (MT-D5 §5 AU-3 test 7 / §2.4).
    #[inline]
    pub(crate) fn has_published(&self) -> bool {
        let pos = self.head.0.load(Ordering::Acquire);
        let Some(slot) = self.slot(pos) else {
            return false;
        };
        slot.seq.load(Ordering::Acquire) == pos.wrapping_add(1)
    }

    /// Whether another producer has already claimed a slot beyond `pos`.
    ///
    /// Used by hidden `start_loop` to relay a control wake whenever a later
    /// producer (such as an alert) claimed a slot behind `pos` and could have
    /// woken control while `slot[pos]` was still unpublished.
    #[inline]
    pub(crate) fn has_tail_beyond(&self, pos: u64) -> bool {
        self.tail.0.load(Ordering::Acquire) != pos.wrapping_add(1)
    }

    /// Enqueues `cmd` without blocking, returning the claimed sequence position
    /// on success or `Err(())` if the ring is full.
    #[inline]
    pub(crate) fn push(&self, cmd: Command) -> Result<u64, ()> {
        let mut pos = self.tail.0.load(Ordering::Relaxed);
        loop {
            let Some(slot) = self.slot(pos) else {
                return Err(());
            };
            let seq = slot.seq.load(Ordering::Acquire);
            let diff = seq.wrapping_sub(pos) as i64;
            match diff.cmp(&0) {
                core::cmp::Ordering::Equal => {
                    match self.tail.0.compare_exchange_weak(
                        pos,
                        pos.wrapping_add(1),
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => {
                            if cfg!(all(loom, loom_mutant = "audio_seq_before_payload")) {
                                slot.seq.store(pos.wrapping_add(1), Ordering::Release);
                                slot.cmd.with_mut(|ptr| {
                                    // SAFETY: Mutant for AU-1a loom test 1 only.
                                    #[allow(unsafe_code)]
                                    unsafe {
                                        *ptr = cmd;
                                    }
                                });
                            } else {
                                slot.cmd.with_mut(|ptr| {
                                    // SAFETY: We exclusively claimed lap `pos` after
                                    // acquiring `seq == pos`.
                                    #[allow(unsafe_code)]
                                    unsafe {
                                        *ptr = cmd;
                                    }
                                });
                                slot.seq.store(pos.wrapping_add(1), Ordering::Release);
                            }
                            return Ok(pos);
                        }
                        Err(actual) => pos = actual,
                    }
                }
                core::cmp::Ordering::Less => return Err(()),
                core::cmp::Ordering::Greater => pos = self.tail.0.load(Ordering::Relaxed),
            }
        }
    }

    /// Pops one published command (single consumer only: IO thread, or control
    /// thread on the drop path after the output unit has stopped).
    #[inline]
    pub(crate) fn pop(&self) -> Option<Command> {
        let pos = self.head.0.load(Ordering::Acquire);
        let slot = self.slot(pos)?;
        let seq = slot.seq.load(Ordering::Acquire);
        let diff = seq.wrapping_sub(pos.wrapping_add(1)) as i64;
        if diff == 0 {
            let cmd = slot.cmd.with(|ptr| {
                // SAFETY: `seq == pos + 1` with Acquire synchronizes with the
                // producer's write and Release store; only the single consumer
                // pops `pos`.
                #[allow(unsafe_code)]
                unsafe {
                    *ptr
                }
            });
            self.head.0.store(pos.wrapping_add(1), Ordering::Release);
            slot.seq
                .store(pos.wrapping_add(self.cap), Ordering::Release);
            Some(cmd)
        } else {
            None
        }
    }

    /// Drains up to [`MAX_DRAIN_PER_CALLBACK`] commands into `out`.
    #[inline]
    pub(crate) fn drain_into(&self, out: &mut [Command; MAX_DRAIN_PER_CALLBACK]) -> usize {
        let mut count = 0usize;
        for dst in out.iter_mut() {
            let Some(cmd) = self.pop() else {
                break;
            };
            *dst = cmd;
            count += 1;
        }
        count
    }
}
