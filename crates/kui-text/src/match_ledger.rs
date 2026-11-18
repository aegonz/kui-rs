//! A mirror of cosmic-text's per-`FontSystem` font-match cache.
//!
//! cosmic-text 0.19.0 caches `get_font_matches` per `FontSystem`, keyed by
//! (family, stretch, style, weight). At the start of every lookup it clears
//! the cache if it holds 256 entries, and `db_mut()` clears it too
//! (`cosmic-text-0.19.0/src/font/system.rs:183`, `:291-294`, `:359-364`).
//! A miss walks every face in the database (889 on the owner's Mac,
//! measured) and costs 5-9 ms (measured, MR-09). cosmic has no hook, so
//! KUI keeps this ledger beside each `FontSystem` and counts a scan when it
//! shapes in a style the ledger has not seen.
//!
//! Every buffer KUI shapes goes through `TextSystem::create_buffer`, and
//! cosmic looks up two keys for it. Its `Buffer::new` first shapes an empty
//! line in `Attrs::new()`: sans-serif at normal weight and style, which is
//! `TextStyle::default()`'s key (`cosmic-text-0.19.0/src/buffer.rs:406-411`).
//! Then the text is shaped in the `TextStyle`'s family (or sans-serif),
//! weight and style (KUI never sets stretch; `text_style_to_attrs`).
//! cosmic's ligature probe and its ellipsis shaping query that second key
//! again (`shape.rs:982`, `:1426-1434`). The ledger notes both keys, in
//! that order, once per buffer.
//!
//! The count is exact while two things hold. First, cosmic's cache stays
//! below its 256-entry cap. A buffer of non-empty text looks its key up at
//! least twice (its run, `shape.rs:304` or `:486`, then its ellipsis), so
//! when that buffer's first lookup brings the cache to 256 entries, the
//! next one finds it full, clears it and scans the key again: a second
//! scan this ledger does not count. From then on the two clear at
//! different points and can differ by one scan per clear. Reaching the cap
//! takes 255 keys besides the default style; 14 families at all 9 weights
//! in both styles make 252 (computed). Second, cosmic's one query of its
//! own does not run: under `TextShaping::Basic`, a named family that lacks
//! a glyph falls back to `Family::Monospace` or `Family::SansSerif` at the
//! same weight and style (`shape.rs:503-522`). That entry can hide a scan,
//! fill cosmic's cache before this ledger fills, or match a sans-serif
//! style this ledger later counts as a scan. A cosmic-text fork that counts
//! inside `get_font_matches` replaces this file. A font loaded through
//! `TextSystem::cosmic_font_system_mut` bypasses `TextSystem::load_font`
//! and so does not clear the ledger; no caller does that.

use std::hash::BuildHasher;

use rustc_hash::{FxBuildHasher, FxHashSet};

use crate::family::FontFamily;
use crate::style::{FontStyle, FontWeight, TextStyle};

/// cosmic-text 0.19.0's `FONT_MATCHES_CACHE_SIZE_LIMIT`.
pub(super) const COSMIC_MATCH_CACHE_LIMIT: usize = 256;

/// The styles one `FontSystem` has matched since its cache last cleared.
#[derive(Debug, Default)]
pub(super) struct FontMatchLedger {
    /// Hashes of the (family id, weight, style) keys, so a lookup hashes no
    /// name and builds no owned key. Two of 256 keys share a 64-bit hash with odds near 2^-49
    /// (computed for a uniform hash), which would under-count one scan.
    seen: FxHashSet<u64>,
}

impl FontMatchLedger {
    /// Note that a buffer in `style` is about to be created: cosmic matches
    /// `TextStyle::default()`'s key, then `style`'s. Counts each scan that
    /// cosmic will make on the calling thread.
    pub(super) fn observe_buffer(&mut self, style: &TextStyle) {
        self.observe_key(None, FontWeight::Normal, FontStyle::Normal);
        self.observe(style);
    }

    /// Note one lookup of `style`'s key. Returns whether cosmic will scan
    /// the database for it, and counts that scan on the calling thread.
    pub(super) fn observe(&mut self, style: &TextStyle) -> bool {
        self.observe_key(style.shape.family, style.shape.weight, style.shape.style)
    }

    fn observe_key(
        &mut self,
        family: Option<FontFamily>,
        weight: FontWeight,
        style: FontStyle,
    ) -> bool {
        if self.seen.len() >= COSMIC_MATCH_CACHE_LIMIT {
            self.seen.clear();
        }
        let key = FxBuildHasher.hash_one((family, weight, style));
        let scans = self.seen.insert(key);
        if scans {
            crate::font_match_scans::note_font_match_scan();
        }
        scans
    }

    /// cosmic cleared its cache: a font load went through `db_mut()`.
    pub(super) fn clear(&mut self) {
        self.seen.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FontMatchScans;

    fn family(index: usize) -> TextStyle {
        TextStyle::default().font_family(format!("Family {index}"))
    }

    #[test]
    fn a_style_scans_once_until_the_ledger_clears() {
        let mut ledger = FontMatchLedger::default();
        let before = FontMatchScans::this_thread();
        assert!(ledger.observe(&TextStyle::default()));
        assert!(!ledger.observe(&TextStyle::default()), "a seen style hits");
        assert!(ledger.observe(&TextStyle::default().bold()));
        assert!(ledger.observe(&TextStyle::default().italic()));
        assert!(ledger.observe(&family(0)), "a named family is its own key");
        ledger.clear();
        assert!(
            ledger.observe(&TextStyle::default()),
            "a cleared ledger scans again"
        );
        let scans = FontMatchScans::this_thread().since(before);
        assert_eq!(scans.total(), 5);
        assert_eq!(scans.worker, 5, "a test thread is a worker");
    }

    #[test]
    fn the_ledger_clears_where_cosmic_clears() {
        // cosmic clears a full cache at the start of the next lookup, hit
        // or miss, so the 257th lookup of any style scans.
        let mut ledger = FontMatchLedger::default();
        for index in 0..COSMIC_MATCH_CACHE_LIMIT {
            assert!(ledger.observe(&family(index)), "style {index} is new");
        }
        assert!(ledger.observe(&family(0)), "the full cache cleared first");
        assert!(!ledger.observe(&family(0)));
    }
}
