//! [`State`]: a link's phase, why, attempt and generation in one word
//! (MT-D1 §3.1).

use std::fmt;

use kui_core::cells::Word;
use kui_core::remote::{HasReach, Reach};

/// A link's data generation: 0 before anything is delivered, 1 at the first open.
///
/// It rises at every open and at every in-stream new generation, never
/// otherwise, so a value stamped with a generation is never mistaken for a
/// later one's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Gen(pub u32);

impl Gen {
    /// The generation after this one. Overflow (four billion opens) is
    /// checked in debug and wraps in release.
    pub(crate) const fn next(self) -> Self {
        debug_assert!(self.0 < u32::MAX, "a link's generation overflowed");
        Self(self.0.wrapping_add(1))
    }
}

/// Where a link is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Phase {
    /// The first open, or the first after a restart, is in flight.
    Connecting = 0,
    /// A stream is open, and its items arrive within the link's stale
    /// limit.
    Live = 1,
    /// A stream is open, but no item was read for `stale_after`: the
    /// server is silent ([`Why::Silent`]) or a full sink holds the read
    /// ([`Why::Paused`]). The stream is kept; its next item read makes the
    /// link Live again, at the same generation.
    Stale = 2,
    /// The stream was lost: the link waits out a backoff, or a new open is
    /// in flight. The why says how it was lost.
    Reconnecting = 3,
    /// The link stopped: its protocol said stop ([`Why::Stopped`]) or it
    /// was closed ([`Why::Cancelled`]). Only a restart opens it again.
    Closed = 4,
}

/// Why a link is in its phase.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Why {
    /// Nothing to add: a Live link.
    None,
    /// The link's first open.
    Start,
    /// The stream finished, or the protocol ended it.
    Ended,
    /// The connect was refused, or the stream failed.
    Failed,
    /// A connect or an open took longer than its timeout.
    TimedOut,
    /// No item was read: for `stale_after` (Stale), or for `dead_after`
    /// of reading (Reconnecting).
    Silent,
    /// A full sink held the read past `stale_after` (Stale). It stays the
    /// why once the read goes on, until the next item read or `dead_after`.
    Paused,
    /// The protocol's `classify` judged the host offline: the link retries
    /// as usual, and the app can say so.
    Offline,
    /// The app asked: a kick ended a wait, or a restart reopened a closed
    /// link.
    Asked,
    /// A new want reopens the stream.
    Want,
    /// The host woke from sleep: the stream from before it is not trusted.
    Woke,
    /// The protocol stopped the link with this code.
    Stopped(u8),
    /// The link was closed: its owner dropped it.
    Cancelled,
}

impl Why {
    /// The why's code (5 bits) and its stop code (8 bits).
    const fn code(self) -> (u64, u64) {
        match self {
            Self::None => (0, 0),
            Self::Start => (1, 0),
            Self::Ended => (2, 0),
            Self::Failed => (3, 0),
            Self::TimedOut => (4, 0),
            Self::Silent => (5, 0),
            Self::Paused => (6, 0),
            Self::Offline => (7, 0),
            Self::Asked => (8, 0),
            Self::Want => (9, 0),
            Self::Woke => (10, 0),
            Self::Stopped(code) => (11, code as u64),
            Self::Cancelled => (12, 0),
        }
    }

    /// The why [`Self::code`] made `code` and `stop` from; an unknown code
    /// (a word no `State` made) reads `None`.
    const fn from_code(code: u64, stop: u8) -> Self {
        match code {
            1 => Self::Start,
            2 => Self::Ended,
            3 => Self::Failed,
            4 => Self::TimedOut,
            5 => Self::Silent,
            6 => Self::Paused,
            7 => Self::Offline,
            8 => Self::Asked,
            9 => Self::Want,
            10 => Self::Woke,
            11 => Self::Stopped(stop),
            12 => Self::Cancelled,
            _ => Self::None,
        }
    }
}

/// A link's state in one word: its phase (3 bits), why (5), stop code (8),
/// attempt (16, saturating) and generation (32).
///
/// The generation is the newest one the link delivered: Connecting and
/// Reconnecting keep it, so a reconnect does not reset what the app has
/// seen. One word, so a [`Latest`](kui_core::cells::Latest) carries it with
/// one store and one load, and any thread reads it whole.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct State(u64);

impl State {
    /// A link's word before its first open: `Connecting(Start)`, attempt
    /// 0, generation 0. A desk's ordered copy and a `Latest<State>` start
    /// from it; the link delivers no state for it.
    pub const START: Self = Self::new(Phase::Connecting, Why::Start, 0, Gen(0));

    const WHY: u32 = 3;
    const STOP: u32 = 8;
    const ATTEMPT: u32 = 16;
    const GEN: u32 = 32;

    /// The state with these fields.
    pub const fn new(phase: Phase, why: Why, attempt: u16, generation: Gen) -> Self {
        let (why, stop) = why.code();
        Self(
            phase as u64
                | why << Self::WHY
                | stop << Self::STOP
                | (attempt as u64) << Self::ATTEMPT
                | (generation.0 as u64) << Self::GEN,
        )
    }

    /// Where the link is.
    pub const fn phase(self) -> Phase {
        match self.0 & 0b111 {
            0 => Phase::Connecting,
            1 => Phase::Live,
            2 => Phase::Stale,
            3 => Phase::Reconnecting,
            _ => Phase::Closed,
        }
    }

    /// Why it is there.
    pub const fn why(self) -> Why {
        Why::from_code(
            (self.0 >> Self::WHY) & 0b1_1111,
            (self.0 >> Self::STOP) as u8,
        )
    }

    /// The open attempt: 0 for the first open after a healthy run, and one
    /// more for each retry since (saturating). The reset is applied when the
    /// stream is dropped (an end, a want, a close), so a Live word keeps the
    /// attempt that opened it.
    pub const fn attempt(self) -> u16 {
        (self.0 >> Self::ATTEMPT) as u16
    }

    /// The newest generation delivered.
    pub const fn generation(self) -> Gen {
        Gen((self.0 >> Self::GEN) as u32)
    }

    /// True when the phase is [`Phase::Live`].
    pub const fn is_live(self) -> bool {
        matches!(self.phase(), Phase::Live)
    }

    /// Whether the server can be reached, as a view tells it: a pure
    /// reading of the word, with no timer. The first rule that holds wins:
    /// Closed is Stopped; Live, or Stale because the app reads slowly
    /// ([`Why::Paused`]), is Live; any other Stale is Stale; the first open
    /// is Connecting; a reopen is Offline when it timed out, when the app's
    /// classifier said offline, or from its second attempt (one quiet retry
    /// is allowed), Stale after silence, and Connecting otherwise.
    pub const fn reach(self) -> Reach {
        match (self.phase(), self.why()) {
            (Phase::Closed, _) => Reach::Stopped,
            (Phase::Live, _) | (Phase::Stale, Why::Paused) => Reach::Live,
            (Phase::Stale, _) => Reach::Stale,
            (Phase::Connecting, _) => Reach::Connecting,
            (Phase::Reconnecting, Why::Offline | Why::TimedOut) => Reach::Offline,
            (Phase::Reconnecting, _) if self.attempt() >= 2 => Reach::Offline,
            (Phase::Reconnecting, Why::Silent) => Reach::Stale,
            (Phase::Reconnecting, _) => Reach::Connecting,
        }
    }

    /// The same state at generation `generation`.
    pub(crate) const fn with_generation(self, generation: Gen) -> Self {
        Self((self.0 & !(u64::MAX << Self::GEN)) | (generation.0 as u64) << Self::GEN)
    }
}

impl Default for State {
    /// [`Self::START`].
    fn default() -> Self {
        Self::START
    }
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("phase", &self.phase())
            .field("why", &self.why())
            .field("attempt", &self.attempt())
            .field("generation", &self.generation().0)
            .finish()
    }
}

impl HasReach for State {
    #[inline]
    fn reach(&self) -> Reach {
        Self::reach(*self)
    }
}

impl Word for State {
    fn to_word(self) -> u64 {
        self.0
    }

    fn from_word(word: u64) -> Self {
        Self(word)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHASES: [Phase; 5] = [
        Phase::Connecting,
        Phase::Live,
        Phase::Stale,
        Phase::Reconnecting,
        Phase::Closed,
    ];

    const WHYS: [Why; 13] = [
        Why::None,
        Why::Start,
        Why::Ended,
        Why::Failed,
        Why::TimedOut,
        Why::Silent,
        Why::Paused,
        Why::Offline,
        Why::Asked,
        Why::Want,
        Why::Woke,
        Why::Stopped(3),
        Why::Cancelled,
    ];

    /// The reading for every phase, why and attempt 0 to 3, against the
    /// table it follows, and the cases a view leans on.
    #[test]
    fn a_state_reads_as_its_reach() {
        for phase in PHASES {
            for why in WHYS {
                for attempt in 0..=3 {
                    let state = State::new(phase, why, attempt, Gen(7));
                    let wanted = match phase {
                        Phase::Closed => Reach::Stopped,
                        Phase::Live => Reach::Live,
                        Phase::Stale if why == Why::Paused => Reach::Live,
                        Phase::Stale => Reach::Stale,
                        Phase::Connecting => Reach::Connecting,
                        Phase::Reconnecting => {
                            if matches!(why, Why::Offline | Why::TimedOut) || attempt >= 2 {
                                Reach::Offline
                            } else if why == Why::Silent {
                                Reach::Stale
                            } else {
                                Reach::Connecting
                            }
                        }
                    };
                    assert_eq!(state.reach(), wanted, "{state:?}");
                    assert_eq!(HasReach::reach(&state), wanted, "the trait's");
                }
            }
        }
        let at = |phase, why, attempt| State::new(phase, why, attempt, Gen(1)).reach();
        assert_eq!(at(Phase::Reconnecting, Why::TimedOut, 0), Reach::Offline);
        assert_eq!(at(Phase::Reconnecting, Why::Failed, 1), Reach::Connecting);
        assert_eq!(at(Phase::Reconnecting, Why::Failed, 2), Reach::Offline);
        assert_eq!(at(Phase::Reconnecting, Why::Silent, 1), Reach::Stale);
        assert_eq!(at(Phase::Stale, Why::Paused, 0), Reach::Live);
        assert_eq!(at(Phase::Stale, Why::Woke, 0), Reach::Stale);
        assert_eq!(at(Phase::Connecting, Why::Start, 3), Reach::Connecting);
        assert_eq!(State::START.reach(), Reach::Connecting);
    }
}
