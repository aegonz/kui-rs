//! Sound bank loading, source-PCM retention and generation-swapped lock-free
//! IO bank table with generation-acknowledged reclamation (MT-D5 §2.9, AU-1b).
//!
//! - The callers' table (`Protocol::caller_banks`: `[AtomicPtr<SoundBank>; 16]`)
//!   is written under `BankStore::inner`'s mutex and holds `'static` addresses.
//! - The IO thread's table (`BankTable`) is immutable once published through
//!   `BankStore::io_table` (`AtomicPtr<BankTable>`) and tagged with a monotonic
//!   `generation: u64`.
//! - The IO thread reads `io_table` with one `Acquire` load and zero locks or
//!   allocations, and publishes `io_ack_below` / `io_kept_min_gen` at the end
//!   of each callback.
//! - Retired tables are freed once `table.generation < io_ack_below` while the
//!   unit may be running, or immediately (when `table.generation < io_kept_min_gen`)
//!   while `unit_running == false` (`Stopped` / `NoOutput`).

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use core::fmt;

use kui_types::sound::SoundBank;

use crate::resample::{resample_clip, resampled_frame_count};
use crate::state::{MAX_BANKS, Protocol};
use crate::sync::{Arc, AtomicPtr, AtomicU32, AtomicU64, Mutex, Ordering, UnsafeCell};
use crate::wav::decode_wav;

/// Maximum clip duration in seconds (MT-D5 §2.9).
pub const MAX_CLIP_DURATION_SECS: u64 = 10;

/// Maximum decoded/resampled PCM footprint per bank in bytes (16 MiB, MT-D5 §2.9).
pub const MAX_BANK_BYTES: usize = 16 * 1024 * 1024;

/// Why loading a sound bank failed.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// All 16 bank slots are already occupied.
    TooManyBanks,
    /// Provided PCM clip count does not match `SoundBank::clips.len()`.
    ClipCountMismatch { expected: usize, got: usize },
    /// A clip has zero frames.
    EmptyClip,
    /// Stereo clip left and right channels have different frame counts.
    ChannelLengthMismatch { left: usize, right: usize },
    /// A clip contains a non-finite (`NaN` or `±Inf`) PCM sample.
    NonFiniteSample,
    /// WAV container or chunk framing is malformed or truncated.
    InvalidWav(&'static str),
    /// WAV format, channel count, sample rate or bit depth is unsupported.
    UnsupportedFormat(&'static str),
    /// A clip exceeds the 10-second duration cap.
    ClipTooLong { frames: usize, max_frames: usize },
    /// Total bank PCM exceeds the 16 MiB per-bank cap.
    BankTooLarge { bytes: usize, max_bytes: usize },
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyBanks => write!(f, "audio bank table is full (max {MAX_BANKS} banks)"),
            Self::ClipCountMismatch { expected, got } => {
                write!(f, "expected {expected} clips for sound bank, got {got}")
            }
            Self::EmptyClip => f.write_str("audio clip cannot be empty"),
            Self::ChannelLengthMismatch { left, right } => {
                write!(
                    f,
                    "stereo channel length mismatch: left={left}, right={right}"
                )
            }
            Self::NonFiniteSample => f.write_str("audio clip contains a non-finite sample"),
            Self::InvalidWav(msg) => write!(f, "invalid WAV audio data: {msg}"),
            Self::UnsupportedFormat(msg) => write!(f, "unsupported WAV format: {msg}"),
            Self::ClipTooLong { frames, max_frames } => {
                write!(
                    f,
                    "audio clip length {frames} frames exceeds cap {max_frames} ({MAX_CLIP_DURATION_SECS}s)"
                )
            }
            Self::BankTooLarge { bytes, max_bytes } => {
                write!(
                    f,
                    "sound bank PCM footprint {bytes} bytes exceeds cap {max_bytes} bytes"
                )
            }
        }
    }
}

impl std::error::Error for LoadError {}

/// Pre-decoded floating-point PCM clip at the output sample rate.
///
/// Mono clips store a single buffer and feed both stereo output channels.
/// All samples are validated finite at construction time.
#[derive(Clone, Debug)]
pub struct PcmClip {
    left: Box<[f32]>,
    right: Option<Box<[f32]>>,
}

impl PcmClip {
    /// Builds a mono clip that feeds both stereo channels.
    ///
    /// Rejects empty clips and clips containing non-finite (`NaN` / `±Inf`)
    /// samples.
    pub fn mono(samples: Vec<f32>) -> Result<Self, LoadError> {
        if samples.is_empty() {
            return Err(LoadError::EmptyClip);
        }
        if !samples.iter().all(|s| s.is_finite()) {
            return Err(LoadError::NonFiniteSample);
        }
        Ok(Self {
            left: samples.into_boxed_slice(),
            right: None,
        })
    }

    /// Builds a non-interleaved stereo clip.
    ///
    /// Rejects empty clips, mismatched channel lengths, and clips containing
    /// non-finite (`NaN` / `±Inf`) samples.
    pub fn stereo(left: Vec<f32>, right: Vec<f32>) -> Result<Self, LoadError> {
        if left.is_empty() {
            return Err(LoadError::EmptyClip);
        }
        if left.len() != right.len() {
            return Err(LoadError::ChannelLengthMismatch {
                left: left.len(),
                right: right.len(),
            });
        }
        if !left.iter().all(|s| s.is_finite()) || !right.iter().all(|s| s.is_finite()) {
            return Err(LoadError::NonFiniteSample);
        }
        Ok(Self {
            left: left.into_boxed_slice(),
            right: Some(right.into_boxed_slice()),
        })
    }

    /// Frame count of this clip.
    #[inline]
    pub fn len(&self) -> usize {
        self.left.len()
    }

    /// Whether this clip has zero frames (always false for constructed clips).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.left.is_empty()
    }

    /// Whether this clip is mono (a single channel feeding both outputs).
    #[inline]
    pub fn is_mono(&self) -> bool {
        self.right.is_none()
    }

    /// Byte size of the stored `f32` PCM sample buffers.
    #[inline]
    pub fn byte_len(&self) -> usize {
        let ch = if self.right.is_some() { 2 } else { 1 };
        self.left
            .len()
            .saturating_mul(ch)
            .saturating_mul(core::mem::size_of::<f32>())
    }

    /// Returns `(left, right)` channel slices of equal length; for mono clips
    /// both slices alias the mono buffer.
    #[inline]
    pub fn channels(&self) -> (&[f32], &[f32]) {
        let right = self.right.as_deref().unwrap_or(&self.left);
        (&self.left, right)
    }
}

/// Source-rate clip retained off the IO thread for future sample-rate changes.
#[derive(Clone, Debug)]
pub(crate) struct SourceClip {
    pub(crate) sample_rate: u32,
    pub(crate) clip: PcmClip,
}

/// Source-rate bank retained off the IO thread for future sample-rate changes.
#[derive(Debug)]
pub(crate) struct SourceBank {
    pub(crate) bank: &'static SoundBank,
    pub(crate) bank_addr: u64,
    pub(crate) clips: Box<[SourceClip]>,
}

/// Decoded bank entry stored in the IO thread's [`BankTable`].
pub(crate) struct PcmBank {
    pub(crate) bank: &'static SoundBank,
    pub(crate) bank_addr: u64,
    pub(crate) clips: Box<[PcmClip]>,
}

/// Immutable generation-tagged snapshot of the 16 bank slots read lock-free by
/// the IO thread.
pub(crate) struct BankTable {
    pub(crate) generation: u64,
    pub(crate) banks: [Option<Arc<PcmBank>>; MAX_BANKS],
    /// Liveness cell checked under `cfg(all(test, loom))` so loom catches any
    /// concurrent or post-free read of a reclaimed `BankTable` without UB.
    #[allow(dead_code)]
    live_cell: UnsafeCell<u64>,
}

impl BankTable {
    fn empty(generation: u64) -> Self {
        Self {
            generation,
            banks: core::array::from_fn(|_| None),
            live_cell: UnsafeCell::new(1),
        }
    }

    fn from_slots(generation: u64, banks: [Option<Arc<PcmBank>>; MAX_BANKS]) -> Self {
        Self {
            generation,
            banks,
            live_cell: UnsafeCell::new(1),
        }
    }

    fn clone_slots(&self, next_generation: u64) -> Self {
        Self {
            generation: next_generation,
            banks: core::array::from_fn(|i| self.banks.get(i).and_then(Clone::clone)),
            live_cell: UnsafeCell::new(1),
        }
    }

    #[inline]
    pub(crate) fn assert_live(&self) {
        #[cfg(all(test, loom))]
        self.live_cell.with(|ptr| {
            // SAFETY: In loom models, `live_cell` tracks concurrent reads vs
            // reclamation writes via `loom::cell::UnsafeCell`.
            #[allow(unsafe_code)]
            let v = unsafe { *ptr };
            assert_eq!(v, 1, "IO thread read a freed BankTable");
        });
    }

    #[inline]
    pub(crate) fn lookup(
        &self,
        bank_index: u8,
        bank_addr: u64,
        clip_slot: u16,
    ) -> Option<(&PcmBank, &PcmClip)> {
        self.assert_live();
        let entry = self.banks.get(usize::from(bank_index))?.as_deref()?;
        if entry.bank_addr != bank_addr {
            return None;
        }
        let clip = entry.clips.get(usize::from(clip_slot))?;
        Some((entry, clip))
    }
}

struct RetiredTable {
    generation: u64,
    ptr: *mut BankTable,
}

// SAFETY: `RetiredTable::ptr` is owned exclusively by `BankStore` and only read
// immutably by the IO thread until reclaimed past `io_ack_below` / `io_kept_min_gen`.
#[allow(unsafe_code)]
unsafe impl Send for RetiredTable {}

struct BankStoreInner {
    current: *mut BankTable,
    next_gen: u64,
    source_version: u64,
    sources: [Option<Arc<SourceBank>>; MAX_BANKS],
    retired: Vec<RetiredTable>,
    /// Under loom, reclaimed tables are poisoned (`live_cell = 0xDEAD`) and
    /// held until `BankStore::drop` so racy mutant reads report clean
    /// causality / assertion failures without dangling-pointer UB.
    #[cfg(all(test, loom))]
    loom_tombstones: Vec<*mut BankTable>,
}

// SAFETY: `BankTable` pointers are exclusively owned by `BankStore` and only
// read immutably by the IO thread until reclaimed past `io_ack_below` /
// `io_kept_min_gen` or in `BankStore::drop` after all `Arc<Shared>` drop.
#[allow(unsafe_code)]
unsafe impl Send for BankStoreInner {}

/// Frees a retired `BankTable` raw pointer (poisoning `live_cell` and deferring
/// final heap deallocation to `BankStore::drop` under `cfg(all(test, loom))` so
/// racy mutant reads fail deterministically without dangling-pointer UB).
#[allow(unsafe_code)]
unsafe fn free_bank_table(
    ptr: *mut BankTable,
    #[cfg(all(test, loom))] tombstones: &mut Vec<*mut BankTable>,
) {
    #[cfg(all(test, loom))]
    {
        unsafe {
            (*ptr).live_cell.with_mut(|cell| {
                *cell = 0xDEAD;
            });
        }
        tombstones.push(ptr);
    }
    #[cfg(not(all(test, loom)))]
    unsafe {
        drop(Box::from_raw(ptr));
    }
}

/// Manages the 16-entry callers' bank pointer table, the source-rate bank
/// copies kept for sample-rate changes, and the generation-swapped immutable
/// [`BankTable`] snapshots read lock-free by the IO thread.
pub(crate) struct BankStore {
    io_table: AtomicPtr<BankTable>,
    /// Highest generation guaranteed unreferenced by any active IO callback
    /// or live/pending/parked voice while the output unit may be running.
    io_ack_below: AtomicU64,
    /// Minimum generation currently held by any voice/tail inside `AudioCore`
    /// (including parked app loops and `NoOutput` voices), or `u64::MAX` when
    /// `AudioCore` holds no voices or fade tails.
    io_kept_min_gen: AtomicU64,
    /// Active output sample rate in Hz.
    pub(crate) active_sample_rate: AtomicU32,
    /// Monotonic epoch bumped whenever control commits a rate swap so the IO
    /// thread rescales voices and rebinds them to the new `BankTable`.
    pub(crate) rate_swap_epoch: AtomicU64,
    /// Serializes output-unit running status (`mark_unit_starting` /
    /// `mark_unit_stopped`) against stopped immediate table reclamation.
    /// Never touched by the IO thread or `SoundTx`.
    /// Strict lock order: `inner` -> `unit_running`.
    unit_running: Mutex<bool>,
    inner: Mutex<BankStoreInner>,
}

impl BankStore {
    pub(crate) fn new(initial_sample_rate: u32) -> Self {
        let raw = Box::into_raw(Box::new(BankTable::empty(1)));
        let store = Self {
            io_table: AtomicPtr::new(raw),
            io_ack_below: AtomicU64::new(0),
            io_kept_min_gen: AtomicU64::new(u64::MAX),
            active_sample_rate: AtomicU32::new(initial_sample_rate.max(1)),
            rate_swap_epoch: AtomicU64::new(0),
            unit_running: Mutex::new(false),
            inner: Mutex::new(BankStoreInner {
                current: raw,
                next_gen: 2,
                source_version: 0,
                sources: core::array::from_fn(|_| None),
                retired: Vec::new(),
                #[cfg(all(test, loom))]
                loom_tombstones: Vec::new(),
            }),
        };
        // Eagerly initialize mutex backing storage during `Audio::open` (e.g.
        // lazy platform mutex allocation on macOS) so the very first `load` +
        // `unload` while stopped returns live allocations to exact baseline.
        #[cfg(not(all(test, loom)))]
        {
            let _inner = store.inner.lock();
            let _running = store.unit_running.lock();
        }
        store
    }

    /// Loads the current IO [`BankTable`] raw pointer (lock-free, zero alloc).
    #[inline]
    pub(crate) fn load_io_table_ptr(&self) -> *const BankTable {
        self.io_table.load(Ordering::Acquire).cast_const()
    }

    /// Reads the generation of an active IO [`BankTable`] pointer.
    ///
    /// # Safety
    /// `ptr` must come from [`Self::load_io_table_ptr`] on the IO thread and
    /// still be unacknowledged for reclamation.
    #[inline]
    #[allow(unsafe_code)]
    pub(crate) unsafe fn table_generation(ptr: *const BankTable) -> u64 {
        let table = unsafe { &*ptr };
        table.assert_live();
        table.generation
    }

    /// IO thread: publishes the minimum generation still referenced by voices
    /// or fade tails (including parked app loops) and acknowledges every
    /// strictly older generation below `cur_gen.min(kept)`.
    #[inline]
    pub(crate) fn record_io_ack(&self, cur_gen: u64, min_held_gen: Option<u64>) {
        let kept = min_held_gen.unwrap_or(u64::MAX);
        self.io_kept_min_gen.store(kept, Ordering::Release);
        let ack_below = if cfg!(all(loom, loom_mutant = "audio_bank_ack_ignores_voice_gen")) {
            cur_gen
        } else {
            kept.min(cur_gen)
        };
        self.io_ack_below.store(ack_below, Ordering::Release);
    }

    /// IO thread: updates `io_kept_min_gen` on a silent callback without
    /// advancing `io_ack_below` (since `io_table` was not loaded).
    #[inline]
    pub(crate) fn record_io_kept_only(&self, min_held_gen: Option<u64>) {
        let kept = min_held_gen.unwrap_or(u64::MAX);
        self.io_kept_min_gen.store(kept, Ordering::Release);
    }

    /// Control thread: marks that the output unit is about to start so
    /// stopped-mode synchronous table reclamation waits for IO acknowledgement.
    pub(crate) fn mark_unit_starting(&self) {
        let mut running = self
            .unit_running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *running = true;
    }

    /// Control thread: marks that `stop()` has returned (zero callbacks in
    /// flight) so retired tables unreferenced by kept voices may be freed at
    /// once.
    pub(crate) fn mark_unit_stopped(&self) {
        let mut running = self
            .unit_running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *running = false;
    }

    /// Reclaims any retired [`BankTable`] instances whose generation is no
    /// longer referenced.
    pub(crate) fn reclaim_retired(&self, protocol: &Protocol) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.reclaim_locked(protocol, &mut inner, None);
    }

    /// Number of currently unfreed retired tables (for tests and diagnostics).
    #[allow(dead_code)]
    pub(crate) fn retired_table_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retired
            .len()
    }

    /// Current active `BankTable` generation (for tests and diagnostics).
    #[allow(dead_code)]
    pub(crate) fn current_generation(&self) -> u64 {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.next_gen.saturating_sub(1)
    }

    /// Decodes WAV clips in `bank`, resamples them to the active output sample
    /// rate off the IO thread, and publishes the new [`BankTable`].
    pub(crate) fn load_wav(
        &self,
        protocol: &Protocol,
        bank: &'static SoundBank,
    ) -> Result<(), LoadError> {
        if bank.clips.is_empty() {
            return Err(LoadError::EmptyClip);
        }

        let mut source_clips = Vec::with_capacity(bank.clips.len());
        let mut source_bytes = 0usize;
        for clip_def in bank.clips {
            let decoded = decode_wav(clip_def.wav)?;
            source_bytes = source_bytes.saturating_add(decoded.clip.byte_len());
            if source_bytes > MAX_BANK_BYTES {
                return Err(LoadError::BankTooLarge {
                    bytes: source_bytes,
                    max_bytes: MAX_BANK_BYTES,
                });
            }
            source_clips.push(SourceClip {
                sample_rate: decoded.sample_rate,
                clip: decoded.clip,
            });
        }

        let source_bank = Arc::new(SourceBank {
            bank,
            bank_addr: core::ptr::from_ref(bank) as usize as u64,
            clips: source_clips.into_boxed_slice(),
        });

        // Resample outside the mutex; retry if a concurrent rate swap changed
        // `active_sample_rate` while resampling.
        loop {
            let target_rate = self.active_sample_rate.load(Ordering::Acquire).max(1);
            let resampled = resample_source_bank(&source_bank, target_rate)?;

            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let current_rate = self.active_sample_rate.load(Ordering::Acquire).max(1);
            if current_rate != target_rate {
                drop(inner);
                continue;
            }
            return self.install_locked(protocol, &mut inner, source_bank, resampled);
        }
    }

    /// Loads (or replaces) pre-decoded PCM clips for `bank` at the active
    /// output sample rate.
    pub(crate) fn load_pcm(
        &self,
        protocol: &Protocol,
        bank: &'static SoundBank,
        clips: Vec<PcmClip>,
    ) -> Result<(), LoadError> {
        if clips.len() != bank.clips.len() {
            return Err(LoadError::ClipCountMismatch {
                expected: bank.clips.len(),
                got: clips.len(),
            });
        }

        let rate = self.active_sample_rate.load(Ordering::Acquire).max(1);
        let max_frames = u64::from(rate).saturating_mul(MAX_CLIP_DURATION_SECS);
        let mut total_bytes = 0usize;
        for clip in &clips {
            if (clip.len() as u64) > max_frames {
                return Err(LoadError::ClipTooLong {
                    frames: clip.len(),
                    max_frames: max_frames as usize,
                });
            }
            total_bytes = total_bytes.saturating_add(clip.byte_len());
            if total_bytes > MAX_BANK_BYTES {
                return Err(LoadError::BankTooLarge {
                    bytes: total_bytes,
                    max_bytes: MAX_BANK_BYTES,
                });
            }
        }

        let bank_addr = core::ptr::from_ref(bank) as usize as u64;
        let source_clips: Vec<SourceClip> = clips
            .iter()
            .cloned()
            .map(|clip| SourceClip {
                sample_rate: rate,
                clip,
            })
            .collect();
        let source_bank = Arc::new(SourceBank {
            bank,
            bank_addr,
            clips: source_clips.into_boxed_slice(),
        });
        let mut target_rate = rate;
        let mut pcm_bank = Arc::new(PcmBank {
            bank,
            bank_addr,
            clips: clips.into_boxed_slice(),
        });

        // Re-check `active_sample_rate` under `self.inner` so a concurrent
        // `commit_rate_swap` cannot leave old-rate PCM installed at the new rate.
        loop {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let current_rate = self.active_sample_rate.load(Ordering::Acquire).max(1);
            if current_rate != target_rate {
                drop(inner);
                target_rate = current_rate;
                pcm_bank = resample_source_bank(&source_bank, target_rate)?;
                continue;
            }
            return self.install_locked(protocol, &mut inner, source_bank, pcm_bank);
        }
    }

    fn install_locked(
        &self,
        protocol: &Protocol,
        inner: &mut BankStoreInner,
        source_bank: Arc<SourceBank>,
        pcm_bank: Arc<PcmBank>,
    ) -> Result<(), LoadError> {
        let bank_ptr = core::ptr::from_ref(source_bank.bank);
        let mut slot_idx = None;
        for (i, slot) in protocol.caller_banks.iter().enumerate() {
            let p = slot.load(Ordering::Acquire).cast_const();
            if p == bank_ptr {
                slot_idx = Some(i);
                break;
            }
            if p.is_null() && slot_idx.is_none() {
                slot_idx = Some(i);
            }
        }
        let Some(idx) = slot_idx else {
            return Err(LoadError::TooManyBanks);
        };

        let generation = inner.next_gen;
        inner.next_gen = inner.next_gen.wrapping_add(1);
        inner.source_version = inner.source_version.wrapping_add(1);
        if let Some(src_dst) = inner.sources.get_mut(idx) {
            *src_dst = Some(source_bank);
        }

        // SAFETY: `inner.current` is a live `BankTable` allocated via `Box::into_raw`.
        #[allow(unsafe_code)]
        let old_gen = unsafe { (*inner.current).generation };
        #[allow(unsafe_code)]
        let mut next = unsafe { (*inner.current).clone_slots(generation) };
        if let Some(dst) = next.banks.get_mut(idx) {
            *dst = Some(pcm_bank);
        }
        let next_raw = Box::into_raw(Box::new(next));
        let old_raw = core::mem::replace(&mut inner.current, next_raw);

        if cfg!(all(loom, loom_mutant = "audio_bank_caller_before_io_table")) {
            if let Some(caller_slot) = protocol.caller_banks.get(idx) {
                caller_slot.store(bank_ptr.cast_mut(), Ordering::Release);
            }
            self.io_table.store(next_raw, Ordering::Release);
        } else {
            // Publish IO table BEFORE callers' slot so any command accepted via
            // `caller_banks` is guaranteed to find the decoded bank on IO.
            self.io_table.store(next_raw, Ordering::Release);
            if let Some(caller_slot) = protocol.caller_banks.get(idx) {
                caller_slot.store(bank_ptr.cast_mut(), Ordering::Release);
            }
        }

        self.reclaim_locked(
            protocol,
            inner,
            Some(RetiredTable {
                generation: old_gen,
                ptr: old_raw,
            }),
        );
        Ok(())
    }

    /// Unloads `bank` if loaded. Already-playing voices keep reading the
    /// retired table until they finish; new drains drop with `unknown_at_io`.
    /// When the output is stopped and no kept voice references the old table,
    /// the old table and bank PCM are freed immediately.
    pub(crate) fn unload(&self, protocol: &Protocol, bank: &'static SoundBank) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bank_ptr = core::ptr::from_ref(bank);
        let mut found = None;
        for (i, slot) in protocol.caller_banks.iter().enumerate() {
            if slot.load(Ordering::Acquire).cast_const() == bank_ptr {
                found = Some(i);
                break;
            }
        }
        let Some(idx) = found else {
            return;
        };

        // Clear callers' slot first so no new push finds this bank, then drop
        // the source PCM copy and publish the updated IO table without it.
        if let Some(caller_slot) = protocol.caller_banks.get(idx) {
            caller_slot.store(core::ptr::null_mut(), Ordering::Release);
        }
        if let Some(src_dst) = inner.sources.get_mut(idx) {
            *src_dst = None;
        }
        inner.source_version = inner.source_version.wrapping_add(1);

        let generation = inner.next_gen;
        inner.next_gen = inner.next_gen.wrapping_add(1);
        // SAFETY: `inner.current` is a live `BankTable` allocated via `Box::into_raw`.
        #[allow(unsafe_code)]
        let old_gen = unsafe { (*inner.current).generation };
        #[allow(unsafe_code)]
        let mut next = unsafe { (*inner.current).clone_slots(generation) };
        if let Some(dst) = next.banks.get_mut(idx) {
            *dst = None;
        }
        let next_raw = Box::into_raw(Box::new(next));
        let old_raw = core::mem::replace(&mut inner.current, next_raw);
        self.io_table.store(next_raw, Ordering::Release);

        self.reclaim_locked(
            protocol,
            &mut inner,
            Some(RetiredTable {
                generation: old_gen,
                ptr: old_raw,
            }),
        );
    }

    /// Returns the monotonic source-bank version (bumped on every `load` or
    /// `unload`) so the control thread can detect stale rate-change resamples
    /// before interrupting live output.
    pub(crate) fn source_version(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .source_version
    }

    /// Snapshots all loaded source-rate banks for the rate-change resample
    /// worker without holding the mutex across resampling.
    pub(crate) fn snapshot_sources(&self) -> (u64, [Option<Arc<SourceBank>>; MAX_BANKS]) {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sources = core::array::from_fn(|i| inner.sources.get(i).and_then(Clone::clone));
        (inner.source_version, sources)
    }

    /// Commits a resampled [`BankTable`] produced by the rate-change worker
    /// while the output unit is stopped (forced-stop window or already
    /// `Stopped`/`NoOutput`).
    ///
    /// Returns `false` if `load` or `unload` changed `source_version` while
    /// resampling so the control thread can re-dispatch with fresh sources.
    pub(crate) fn commit_rate_swap(
        &self,
        protocol: &Protocol,
        target_rate: u32,
        expected_source_version: u64,
        entries: [Option<Arc<PcmBank>>; MAX_BANKS],
    ) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.source_version != expected_source_version {
            return false;
        }
        let generation = inner.next_gen;
        inner.next_gen = inner.next_gen.wrapping_add(1);
        // SAFETY: `inner.current` is a live `BankTable` allocated via `Box::into_raw`.
        #[allow(unsafe_code)]
        let old_gen = unsafe { (*inner.current).generation };
        let next = BankTable::from_slots(generation, entries);
        let next_raw = Box::into_raw(Box::new(next));
        let old_raw = core::mem::replace(&mut inner.current, next_raw);

        self.active_sample_rate
            .store(target_rate.max(1), Ordering::Release);
        self.io_table.store(next_raw, Ordering::Release);
        self.rate_swap_epoch.fetch_add(1, Ordering::Release);

        self.reclaim_locked(
            protocol,
            &mut inner,
            Some(RetiredTable {
                generation: old_gen,
                ptr: old_raw,
            }),
        );
        true
    }

    fn reclaim_locked(
        &self,
        protocol: &Protocol,
        inner: &mut BankStoreInner,
        just_retired: Option<RetiredTable>,
    ) {
        let safe_below = if cfg!(all(loom, loom_mutant = "audio_bank_free_immediately")) {
            u64::MAX
        } else if cfg!(all(
            loom,
            loom_mutant = "audio_bank_stopped_free_skips_unit_lock"
        )) {
            if matches!(
                protocol.load_state(),
                crate::state::RunState::Stopped | crate::state::RunState::NoOutput
            ) {
                self.io_kept_min_gen.load(Ordering::Acquire)
            } else {
                self.io_ack_below.load(Ordering::Acquire)
            }
        } else {
            let running = self
                .unit_running
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *running {
                self.io_ack_below.load(Ordering::Acquire)
            } else {
                self.io_kept_min_gen.load(Ordering::Acquire)
            }
        };

        if let Some(entry) = just_retired {
            if entry.generation < safe_below {
                // SAFETY: `entry.generation < safe_below` guarantees neither an
                // active IO callback nor any kept voice/tail references `entry.ptr`.
                #[allow(unsafe_code)]
                unsafe {
                    free_bank_table(
                        entry.ptr,
                        #[cfg(all(test, loom))]
                        &mut inner.loom_tombstones,
                    );
                }
            } else {
                inner.retired.push(entry);
            }
        }

        let mut i = 0usize;
        while i < inner.retired.len() {
            let can_free = inner
                .retired
                .get(i)
                .is_some_and(|entry| entry.generation < safe_below);
            if can_free {
                let entry = inner.retired.swap_remove(i);
                // SAFETY: `entry.generation < safe_below` guarantees no live IO
                // callback or kept voice/tail references `entry.ptr`.
                #[allow(unsafe_code)]
                unsafe {
                    free_bank_table(
                        entry.ptr,
                        #[cfg(all(test, loom))]
                        &mut inner.loom_tombstones,
                    );
                }
            } else {
                i += 1;
            }
        }

        if inner.retired.is_empty() && inner.retired.capacity() > 0 {
            inner.retired = Vec::new();
        }
    }
}

impl Drop for BankStore {
    fn drop(&mut self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // SAFETY: `BankStore::drop` runs only when the final `Arc<Shared>` is
        // dropped, after the output has stopped and no IO callback or voice can
        // hold a pointer into any `BankTable`. Every pointer came from
        // `Box::into_raw`.
        #[allow(unsafe_code)]
        unsafe {
            drop(Box::from_raw(inner.current));
            for entry in inner.retired.drain(..) {
                drop(Box::from_raw(entry.ptr));
            }
            #[cfg(all(test, loom))]
            for ptr in inner.loom_tombstones.drain(..) {
                drop(Box::from_raw(ptr));
            }
        }
    }
}

/// Resamples every clip of a [`SourceBank`] to `target_rate`, enforcing the
/// 16 MiB bank cap.
pub(crate) fn resample_source_bank(
    source: &SourceBank,
    target_rate: u32,
) -> Result<Arc<PcmBank>, LoadError> {
    // Reject banks that will exceed the 10 s per-clip or 16 MiB bank caps at
    // `target_rate` before allocating or running the sinc resampler.
    let mut predicted_bytes = 0usize;
    for sc in source.clips.iter() {
        let out_frames = resampled_frame_count(sc.clip.len(), sc.sample_rate, target_rate)?;
        let channels = if sc.clip.is_mono() { 1usize } else { 2usize };
        let clip_bytes = out_frames
            .saturating_mul(channels)
            .saturating_mul(core::mem::size_of::<f32>());
        predicted_bytes = predicted_bytes.saturating_add(clip_bytes);
        if predicted_bytes > MAX_BANK_BYTES {
            return Err(LoadError::BankTooLarge {
                bytes: predicted_bytes,
                max_bytes: MAX_BANK_BYTES,
            });
        }
    }
    let mut clips = Vec::with_capacity(source.clips.len());
    let mut total_bytes = 0usize;
    for sc in source.clips.iter() {
        let resampled = resample_clip(&sc.clip, sc.sample_rate, target_rate)?;
        total_bytes = total_bytes.saturating_add(resampled.byte_len());
        if total_bytes > MAX_BANK_BYTES {
            return Err(LoadError::BankTooLarge {
                bytes: total_bytes,
                max_bytes: MAX_BANK_BYTES,
            });
        }
        clips.push(resampled);
    }
    Ok(Arc::new(PcmBank {
        bank: source.bank,
        bank_addr: source.bank_addr,
        clips: clips.into_boxed_slice(),
    }))
}

/// Resamples a full 16-slot source snapshot to `target_rate` on the background
/// resample worker thread.
pub(crate) fn resample_snapshot(
    sources: &[Option<Arc<SourceBank>>; MAX_BANKS],
    target_rate: u32,
) -> Result<[Option<Arc<PcmBank>>; MAX_BANKS], LoadError> {
    let mut out: [Option<Arc<PcmBank>>; MAX_BANKS] = core::array::from_fn(|_| None);
    for (i, slot) in sources.iter().enumerate() {
        if let Some(src) = slot {
            let bank = resample_source_bank(src, target_rate)?;
            if let Some(dst) = out.get_mut(i) {
                *dst = Some(bank);
            }
        }
    }
    Ok(out)
}
