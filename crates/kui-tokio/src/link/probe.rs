//! [`Probe`]: a link's facts, read from any thread with no lock and no
//! mark, and the press guard [`fresh_at_press`] (MT-D1 §3.1, §3.4 R7).
//!
//! The wake's handling between the threads (the UI end's [`Probe::woke`],
//! the supervisor's [`Probe::answer`] and the reads) is modelled under loom
//! in `tests/loom_probe.rs` (F-599), which includes this file and
//! `state.rs` by path, with loom's atomics through `crate::sync`. Under
//! `cfg(loom_mutant = "...")` this file carries one deliberate bug, which
//! those models must catch; no other build sets it.

use std::fmt;
use std::time::{Duration, Instant};

use kui_core::cells::Word;

use super::state::{Gen, Phase, State, Why};
use crate::sync::{Arc, AtomicU32, AtomicU64, Ordering};

/// The ack's store: `Relaxed` in the `probe_relaxed_ack` mutant, so a
/// reader that loads the ack need not see the stores before it.
const ACK: Ordering = if cfg!(loom_mutant = "probe_relaxed_ack") {
    Ordering::Relaxed
} else {
    Ordering::Release
};

/// The words a probe reads and the supervisor writes.
struct Facts {
    /// The published [`State`].
    word: AtomicU64,
    /// The newest delivered item's read time: 0 for none, else its
    /// nanoseconds past `base`, plus one.
    last_rx: AtomicU64,
    /// `Rx::n` of the newest item read.
    received: AtomicU64,
    /// Wakes the UI's end has seen (`Link::woke`).
    woke: AtomicU32,
    /// Wakes the supervisor has handled.
    acked: AtomicU32,
    /// The instant `last_rx` counts from: the link's open, on the
    /// runtime's clock, so no later read time is before it.
    base: Instant,
}

/// A link's facts: its state, its newest delivered item's read time and
/// how many items it read. Cloned freely, read from any thread: each read
/// is three atomic loads, with no lock, no mark and no wake.
///
/// Fresh means [`Self::state`] is Live and [`Self::last_rx`] within the
/// app's own age limit. Between `Link::woke` and the supervisor's answer
/// to it, `state` reads `Stale(Woke)` and `last_rx` reads `None`, on every
/// thread, so no data from before the host slept counts as fresh.
#[derive(Clone)]
pub struct Probe(Arc<Facts>);

impl Probe {
    pub(crate) fn new(base: Instant) -> Self {
        Self(Arc::new(Facts {
            word: AtomicU64::new(State::START.to_word()),
            last_rx: AtomicU64::new(0),
            received: AtomicU64::new(0),
            woke: AtomicU32::new(0),
            acked: AtomicU32::new(0),
            base,
        }))
    }

    /// The link's state: `Stale(Woke)` while a wake is not yet handled
    /// (unless Closed), else the published word.
    pub fn state(&self) -> State {
        let facts = &*self.0;
        // The ack first: an ack seen makes every store before it seen.
        let (acked, word) = if cfg!(loom_mutant = "probe_word_before_ack") {
            let word = facts.word.load(Ordering::Acquire);
            (facts.acked.load(Ordering::Acquire), word)
        } else {
            let acked = facts.acked.load(Ordering::Acquire);
            (acked, facts.word.load(Ordering::Acquire))
        };
        let word = State::from_word(word);
        if facts.woke.load(Ordering::Acquire) != acked && word.phase() != Phase::Closed {
            return State::new(Phase::Stale, Why::Woke, word.attempt(), word.generation());
        }
        word
    }

    /// When the newest delivered item was read; `None` before the first,
    /// after a wake, and while a wake is not yet handled.
    pub fn last_rx(&self) -> Option<Instant> {
        let facts = &*self.0;
        let (acked, raw) = if cfg!(loom_mutant = "probe_rx_before_ack") {
            let raw = facts.last_rx.load(Ordering::Acquire);
            (facts.acked.load(Ordering::Acquire), raw)
        } else {
            let acked = facts.acked.load(Ordering::Acquire);
            (acked, facts.last_rx.load(Ordering::Acquire))
        };
        if raw == 0 || facts.woke.load(Ordering::Acquire) != acked {
            return None;
        }
        facts.base.checked_add(Duration::from_nanos(raw - 1))
    }

    /// `Rx::n` of the newest item read, pending ones included: monotone
    /// across reconnects and generations.
    pub fn received(&self) -> u64 {
        self.0.received.load(Ordering::Acquire)
    }

    /// Stores the published word.
    pub(crate) fn store_word(&self, state: State) {
        self.0.word.store(state.to_word(), Ordering::Release);
    }

    /// A delivered item read at `at`.
    pub(crate) fn store_last_rx(&self, at: Instant) {
        let since = at.saturating_duration_since(self.0.base).as_nanos();
        let since = u64::try_from(since).unwrap_or(u64::MAX - 1);
        self.0.last_rx.store(since + 1, Ordering::Release);
    }

    /// The newest item read is the `n`th.
    pub(crate) fn store_received(&self, n: u64) {
        self.0.received.store(n, Ordering::Release);
    }

    /// The UI's end saw its `woke`th wake: from here on, until the
    /// supervisor answers it, the reads claim nothing fresh. The UI end
    /// writes only this counter: the word and `last_rx` have one writer,
    /// the supervisor.
    pub(crate) fn woke(&self, woke: u32) {
        if cfg!(loom_mutant = "probe_word_from_ui") {
            // The UI end stores `Stale(Woke)` over the word and clears
            // `last_rx` itself, racing the supervisor's own stores.
            let word = State::from_word(self.0.word.load(Ordering::Acquire));
            let stale = State::new(Phase::Stale, Why::Woke, word.attempt(), word.generation());
            self.0.word.store(stale.to_word(), Ordering::Release);
            self.0.last_rx.store(0, Ordering::Release);
            return;
        }
        let woke = if cfg!(loom_mutant = "probe_wake_as_flag") {
            woke.min(1)
        } else {
            woke
        };
        self.0.woke.store(woke, Ordering::Release);
    }

    /// The supervisor handled every wake up to the `woke`th, after the
    /// stream's drop and the word's store: no delivered item counts any
    /// more (`last_rx` clears), then the ack, last. Also while Closed: the
    /// reads ignore a wake there, but a restart would read `Stale(Woke)`
    /// until the next wake.
    pub(crate) fn answer(&self, woke: u32) {
        if cfg!(loom_mutant = "probe_ack_before_clear") {
            self.0.acked.store(woke, ACK);
            self.0.last_rx.store(0, Ordering::Release);
            return;
        }
        let woke = if cfg!(loom_mutant = "probe_wake_as_flag") {
            woke.min(1)
        } else {
            woke
        };
        self.0.last_rx.store(0, Ordering::Release);
        if cfg!(loom_mutant = "probe_ack_skips_closed")
            && State::from_word(self.0.word.load(Ordering::Relaxed)).phase() == Phase::Closed
        {
            return;
        }
        self.0.acked.store(woke, ACK);
    }
}

impl fmt::Debug for Probe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Probe")
            .field("state", &self.state())
            .field("last_rx", &self.last_rx())
            .field("received", &self.received())
            .finish()
    }
}

/// The press guard (MT-D1 §3.4 R7): a press may act on a row only when the
/// probe reads Live at the desk's generation, the desk's ordered copy is
/// Live, and the row and the key map are at that generation.
///
/// `desk` is the desk's copy of the ordered [`State`]: its phase and
/// generation. It takes no age: the row's own receive time, or the link's
/// age, stays the app's to check.
pub fn fresh_at_press(probe: &Probe, desk: (Phase, Gen), row_gen: Gen, keys_gen: Gen) -> bool {
    let (phase, generation) = desk;
    let state = probe.state();
    state.is_live()
        && state.generation() == generation
        && phase == Phase::Live
        && row_gen == generation
        && keys_gen == generation
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::time::Instant;

    use super::{Probe, fresh_at_press};
    use crate::link::state::{Gen, Phase, State, Why};

    /// R7 refuses a press when any one of its facts is off: the probe not
    /// Live, or at another generation than the desk; a wake not answered;
    /// the desk's copy not Live; the row or the key map from another
    /// generation.
    #[test]
    fn a_press_needs_every_fact_at_the_desks_generation() {
        let probe = Probe::new(Instant::now());
        let g = Gen(3);
        let live = State::new(Phase::Live, Why::None, 0, g);
        probe.store_word(live);
        assert!(fresh_at_press(&probe, (Phase::Live, g), g, g));
        assert!(
            !fresh_at_press(&probe, (Phase::Stale, g), g, g),
            "desk not Live"
        );
        assert!(
            !fresh_at_press(&probe, (Phase::Live, Gen(2)), g, g),
            "desk behind"
        );
        assert!(
            !fresh_at_press(&probe, (Phase::Live, g), Gen(2), g),
            "an old row"
        );
        assert!(
            !fresh_at_press(&probe, (Phase::Live, g), g, Gen(2)),
            "an old key map"
        );
        probe.store_word(State::new(Phase::Stale, Why::Silent, 0, g));
        assert!(
            !fresh_at_press(&probe, (Phase::Live, g), g, g),
            "probe Stale"
        );
        probe.store_word(State::new(Phase::Live, Why::None, 0, Gen(4)));
        assert!(
            !fresh_at_press(&probe, (Phase::Live, g), g, g),
            "probe ahead"
        );
        probe.store_word(live);
        probe.woke(1);
        assert!(
            !fresh_at_press(&probe, (Phase::Live, g), g, g),
            "a wake unanswered"
        );
        probe.answer(1);
        assert!(fresh_at_press(&probe, (Phase::Live, g), g, g));
    }
}
