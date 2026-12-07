//! Pre-decoded PCM clips and the lock-free IO bank table for AU-1a.
//!
//! AU-1b extends bank loading with WAV decoding, offline windowed-sinc
//! resampling and generation-reclaimed table swaps. In AU-1a, callers load
//! pre-built [`PcmClip`] buffers through [`crate::Audio::load_pcm`], while the
//! IO thread reads the active [`BankTable`] with one `Acquire` pointer load
//! and zero locks or allocations.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use core::fmt;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, Mutex};

use kui_types::sound::SoundBank;

use crate::state::{MAX_BANKS, Protocol};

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

    /// Returns `(left, right)` channel slices of equal length; for mono clips
    /// both slices alias the mono buffer.
    #[inline]
    pub fn channels(&self) -> (&[f32], &[f32]) {
        let right = self.right.as_deref().unwrap_or(&self.left);
        (&self.left, right)
    }
}

/// Decoded bank entry stored in the IO thread's [`BankTable`].
pub(crate) struct PcmBank {
    pub(crate) bank: &'static SoundBank,
    pub(crate) bank_addr: u64,
    pub(crate) clips: Box<[PcmClip]>,
}

/// Immutable snapshot of the 16 bank slots read lock-free by the IO thread.
pub(crate) struct BankTable {
    pub(crate) banks: [Option<Arc<PcmBank>>; MAX_BANKS],
}

impl BankTable {
    fn empty() -> Self {
        Self {
            banks: core::array::from_fn(|_| None),
        }
    }

    fn clone_slots(&self) -> Self {
        Self {
            banks: core::array::from_fn(|i| {
                self.banks
                    .get(i)
                    .and_then(|slot| slot.as_ref().map(Arc::clone))
            }),
        }
    }

    #[inline]
    pub(crate) fn lookup(
        &self,
        bank_index: u8,
        bank_addr: u64,
        clip_slot: u16,
    ) -> Option<(&PcmBank, &PcmClip)> {
        let entry = self.banks.get(usize::from(bank_index))?.as_deref()?;
        if entry.bank_addr != bank_addr {
            return None;
        }
        let clip = entry.clips.get(usize::from(clip_slot))?;
        Some((entry, clip))
    }
}

struct BankStoreInner {
    current: *mut BankTable,
    retired: Vec<*mut BankTable>,
}

// SAFETY: `BankTable` pointers are exclusively owned by `BankStore` and only
// read immutably by the IO thread until `BankStore::drop` frees them after
// `Audio` has stopped the output and every `Arc<Shared>` has dropped.
#[allow(unsafe_code)]
unsafe impl Send for BankStoreInner {}

/// Manages the 16-entry callers' bank pointer table and the immutable
/// [`BankTable`] snapshots read lock-free by the IO thread.
pub(crate) struct BankStore {
    io_table: AtomicPtr<BankTable>,
    inner: Mutex<BankStoreInner>,
}

impl BankStore {
    pub(crate) fn new() -> Self {
        let raw = Box::into_raw(Box::new(BankTable::empty()));
        Self {
            io_table: AtomicPtr::new(raw),
            inner: Mutex::new(BankStoreInner {
                current: raw,
                retired: Vec::new(),
            }),
        }
    }

    /// Loads the current IO [`BankTable`] raw pointer (lock-free, zero alloc).
    ///
    /// The returned pointer remains valid and immutable for the lifetime of
    /// `self` (`Arc<Shared>`).
    #[inline]
    pub(crate) fn load_io_table_ptr(&self) -> *const BankTable {
        self.io_table.load(Ordering::Acquire).cast_const()
    }

    /// Loads (or replaces) pre-decoded PCM clips for `bank`.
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
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bank_ptr = core::ptr::from_ref(bank);
        let bank_addr = bank_ptr as usize as u64;

        // Reuse existing slot if this static bank is already loaded, otherwise
        // take the first empty slot.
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

        // SAFETY: `inner.current` is a live `BankTable` allocated via `Box::into_raw`.
        #[allow(unsafe_code)]
        let mut next = unsafe { (*inner.current).clone_slots() };
        if let Some(dst) = next.banks.get_mut(idx) {
            *dst = Some(Arc::new(PcmBank {
                bank,
                bank_addr,
                clips: clips.into_boxed_slice(),
            }));
        }
        let next_raw = Box::into_raw(Box::new(next));
        let old = core::mem::replace(&mut inner.current, next_raw);
        inner.retired.push(old);

        // Publish IO table first so any command accepted through `caller_banks`
        // finds the decoded bank immediately on the IO thread.
        self.io_table.store(next_raw, Ordering::Release);
        if let Some(caller_slot) = protocol.caller_banks.get(idx) {
            caller_slot.store(bank_ptr.cast_mut(), Ordering::Release);
        }
        Ok(())
    }

    /// Unloads `bank` if loaded. Already-playing voices keep reading the
    /// retired table until they finish; new drains drop with `unknown_at_io`.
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

        // Clear callers' slot first so no new push finds this bank, then publish
        // the updated IO table with this slot emptied.
        if let Some(caller_slot) = protocol.caller_banks.get(idx) {
            caller_slot.store(core::ptr::null_mut(), Ordering::Release);
        }
        // SAFETY: `inner.current` is a live `BankTable` allocated via `Box::into_raw`.
        #[allow(unsafe_code)]
        let mut next = unsafe { (*inner.current).clone_slots() };
        if let Some(dst) = next.banks.get_mut(idx) {
            *dst = None;
        }
        let next_raw = Box::into_raw(Box::new(next));
        let old = core::mem::replace(&mut inner.current, next_raw);
        inner.retired.push(old);
        self.io_table.store(next_raw, Ordering::Release);
    }
}

impl Drop for BankStore {
    fn drop(&mut self) {
        let inner = self
            .inner
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // SAFETY: `BankStore::drop` runs only when the final `Arc<Shared>` is
        // dropped, after the output has stopped and no IO callback or voice can
        // hold a pointer into any `BankTable`. Every pointer came from
        // `Box::into_raw`.
        #[allow(unsafe_code)]
        unsafe {
            drop(Box::from_raw(inner.current));
            for ptr in inner.retired.drain(..) {
                drop(Box::from_raw(ptr));
            }
        }
    }
}
