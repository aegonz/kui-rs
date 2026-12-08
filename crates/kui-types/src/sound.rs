//! Plain audio cue value types: [`Clip`], [`SoundBank`], [`Sound`] and
//! [`Source`].
//!
//! These are data-only values shared between theme crates (which declare
//! `static` [`SoundBank`]s and `const` [`Sound`] handles), widgets, the core's
//! staged cue slots and `kui-audio`. A [`SoundBank`]'s identity is its static
//! address, so [`Sound`] compares bank pointers rather than names or bytes, and
//! [`SoundBank`] is intentionally neither `Copy` nor `Clone`.

use core::fmt;
use core::hash::{Hash, Hasher};

/// One clip of a [`SoundBank`]: a WAV file's bytes, decoded when the bank
/// loads.
#[derive(Clone, Copy)]
pub struct Clip {
    /// Human-readable clip name for diagnostics and traces.
    pub name: &'static str,
    /// Raw encoded WAV bytes (for example from `include_bytes!`).
    pub wav: &'static [u8],
}

impl fmt::Debug for Clip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Clip")
            .field("name", &self.name)
            .field("wav_bytes", &self.wav.len())
            .finish()
    }
}

/// The clips one crate ships together.
///
/// Declare a bank as `static`: identity is the bank's address, and a `const`
/// bank has a different address at each use.
pub struct SoundBank {
    /// Human-readable bank name for diagnostics and traces.
    pub name: &'static str,
    /// The clips in this bank, indexed by [`Sound::slot`].
    pub clips: &'static [Clip],
}

impl fmt::Debug for SoundBank {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SoundBank")
            .field("name", &self.name)
            .field("clips", &self.clips.len())
            .finish()
    }
}

/// One clip of one [`SoundBank`]: 16 bytes, equal when the bank is the same
/// `static` and the slot matches.
#[derive(Clone, Copy)]
pub struct Sound {
    bank: &'static SoundBank,
    slot: u16,
}

impl Sound {
    /// Constructs a handle to `bank.clips[slot]`.
    ///
    /// Panics (a compile error in a `const`) when `slot` is past the bank's
    /// clips.
    #[inline]
    pub const fn new(bank: &'static SoundBank, slot: u16) -> Self {
        assert!(
            (slot as usize) < bank.clips.len(),
            "Sound::new: slot out of bounds for SoundBank"
        );
        Self { bank, slot }
    }

    /// The bank this sound belongs to.
    #[inline]
    pub const fn bank(self) -> &'static SoundBank {
        self.bank
    }

    /// The index of this clip within [`Self::bank`].
    #[inline]
    pub const fn slot(self) -> u16 {
        self.slot
    }
}

impl PartialEq for Sound {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        core::ptr::eq(self.bank, other.bank) && self.slot == other.slot
    }
}

impl Eq for Sound {}

impl Hash for Sound {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        core::ptr::hash(self.bank, state);
        self.slot.hash(state);
    }
}

impl fmt::Debug for Sound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sound")
            .field("bank", &self.bank.name)
            .field("slot", &self.slot)
            .finish()
    }
}

/// Who a sound is for: the feel's UI feedback, or the app's alert.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// UI feel feedback (clicks, ticks, transitions).
    Feel = 0,
    /// Application alert (a finished task, alarms, notifications).
    App = 1,
}

#[cfg(test)]
mod tests {
    use core::mem::size_of;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    use super::{Clip, Sound, SoundBank, Source};

    static BANK_A: SoundBank = SoundBank {
        name: "alpha",
        clips: &[
            Clip {
                name: "click",
                wav: b"RIFF_FAKE_WAV_PAYLOAD_BYTES_DO_NOT_DUMP",
            },
            Clip {
                name: "tick",
                wav: &[1, 2, 3, 4],
            },
        ],
    };

    static BANK_B: SoundBank = SoundBank {
        name: "alpha",
        clips: &[Clip {
            name: "click",
            wav: b"RIFF_FAKE_WAV_PAYLOAD_BYTES_DO_NOT_DUMP",
        }],
    };

    const CLICK: Sound = Sound::new(&BANK_A, 0);
    const TICK: Sound = Sound::new(&BANK_A, 1);

    #[test]
    fn sound_layout_is_16_bytes_with_option_niche() {
        assert_eq!(size_of::<Sound>(), 16);
        assert_eq!(size_of::<Option<Sound>>(), 16);
        assert_eq!(size_of::<Source>(), 1);
    }

    #[test]
    fn sound_accessors_and_const_construction() {
        assert!(core::ptr::eq(CLICK.bank(), &raw const BANK_A));
        assert_eq!(CLICK.slot(), 0);
        assert!(core::ptr::eq(TICK.bank(), &raw const BANK_A));
        assert_eq!(TICK.slot(), 1);
    }

    #[test]
    fn sound_identity_is_bank_address_and_slot() {
        let same = Sound::new(&BANK_A, 0);
        let other_bank = Sound::new(&BANK_B, 0);

        assert_eq!(CLICK, same);
        assert_ne!(CLICK, TICK);
        assert_ne!(
            CLICK, other_bank,
            "two static banks with identical names and bytes have distinct identity"
        );

        let hash_of = |s: Sound| {
            let mut h = DefaultHasher::new();
            s.hash(&mut h);
            h.finish()
        };
        assert_eq!(hash_of(CLICK), hash_of(same));
    }

    #[test]
    #[should_panic(expected = "slot out of bounds")]
    fn sound_new_panics_on_out_of_bounds_slot() {
        let _ = Sound::new(&BANK_A, 2);
    }

    #[test]
    fn debug_formats_metadata_without_dumping_wav_bytes() {
        let clip_dbg = format!("{:?}", BANK_A.clips[0]);
        assert!(clip_dbg.contains("click"), "{clip_dbg}");
        assert!(
            clip_dbg.contains(&BANK_A.clips[0].wav.len().to_string()),
            "{clip_dbg}"
        );
        assert!(!clip_dbg.contains("RIFF_FAKE"), "{clip_dbg}");

        let bank_dbg = format!("{:?}", &BANK_A);
        assert!(bank_dbg.contains("alpha"), "{bank_dbg}");
        assert!(bank_dbg.contains('2'), "{bank_dbg}");
        assert!(!bank_dbg.contains("RIFF_FAKE"), "{bank_dbg}");

        let sound_dbg = format!("{CLICK:?}");
        assert!(sound_dbg.contains("alpha"), "{sound_dbg}");
        assert!(sound_dbg.contains('0'), "{sound_dbg}");
        assert!(!sound_dbg.contains("RIFF_FAKE"), "{sound_dbg}");
    }

    #[test]
    fn source_discriminants_are_stable() {
        assert_eq!(Source::Feel as u8, 0);
        assert_eq!(Source::App as u8, 1);
        assert_ne!(Source::Feel, Source::App);
    }
}
