//! The presented-time ring: the platform's presented handlers (Metal's, on
//! macOS) hand each drawable's presented time to the window's render
//! thread through it.
//!
//! A presented handler runs on a thread Metal does not name, some time
//! after the drawable reached the glass (or was dropped). It pushes one
//! [`PresentedEntry`]; the render thread drains them in push order with its
//! own [`PresentedReader`] and pairs each with the frame that presented
//! the drawable. The ring allocates once, in [`PresentedRing::new`]; a push
//! and a drain take no lock and allocate nothing.
//!
//! What the two sides share is the ring itself: a ticket counter (`head`)
//! and, per slot, a sequence word and two value words, all atomics. The
//! reader's position and its dropped count live in the [`PresentedReader`]
//! the render thread owns, which no other thread touches.
//!
//! Each push takes the next ticket `t` from `head` and writes slot
//! `t % capacity` as a sequence lock whose word carries the ticket: it
//! claims the slot by moving its sequence word from an even value below
//! `2t + 1` to `2t + 1`, stores the drawable's id and its presented time,
//! then stores `2t + 2`. The ticket in the word is what lets the reader
//! tell the entry it expects (`2t + 2`) from one not written yet (lower)
//! and from a later push that lapped it (higher). A push that finds a
//! later ticket's claim already in its slot gives its entry up: the reader
//! counts it as dropped when it reaches the slot. A push that finds an
//! earlier ticket's store in progress in its slot spins until that store
//! ends, a few word stores; that needs a full ring of entries pushed
//! between the two, which a window's presents never come near.
//!
//! Orderings, as in [`crate::SeqWords`]: the value words are stored with
//! `Release` and loaded with `Acquire`, so a reader that loads a value of a
//! later push has observed that push's odd claim, and its second load of
//! the sequence word differs from its first. The closing `2t + 2` is stored
//! with `Release` and first loaded with `Acquire`, so a reader that sees it
//! loads push `t`'s values or a later push's. The claim is a
//! compare-exchange with `Acquire`, so the value stores cannot move above
//! it. `head` orders nothing: the reader uses it only to bound its drain
//! and to skip a lapped range, never to find a value. The loom models in
//! `tests/loom_handoffs.rs` include this file and check it.

use crate::sync::{AtomicU64, Ordering, spin_loop};

/// Entries a window's ring holds before the oldest unread one is dropped.
///
/// 32 is 133 ms of presents at 240 Hz, against a drain after every present
/// and at every render-thread wake, while a reading arrives one to three
/// refreshes after its present.
pub const PRESENTED_RING_CAPACITY: usize = 32;

/// One presented handler's reading of its drawable.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresentedEntry {
    /// The drawable's `drawableID`, unique per layer.
    pub drawable_id: u64,
    /// When the drawable reached the glass, in seconds on the platform's
    /// presentation clock: on macOS, Metal's `presentedTime`, on
    /// `CACurrentMediaTime`'s clock. The host that pushes the entry is the
    /// one that turns it into an `Instant`. 0 means no reading: Metal
    /// reports 0 for a drawable it could not time, or did not show.
    pub presented_host_s: f64,
}

impl PresentedEntry {
    /// The presented time in seconds on the platform's presentation
    /// clock, or `None` when the handler had no reading: a time of 0, or
    /// one that is not a positive finite number, is never a time.
    pub fn reading_host_s(self) -> Option<f64> {
        (self.presented_host_s.is_finite() && self.presented_host_s > 0.0)
            .then_some(self.presented_host_s)
    }
}

/// How a push stores its two value words. A mutant stores them `Relaxed`,
/// which lets a reader load a later push's word without seeing its claim.
const VALUE_STORE: Ordering = if cfg!(loom_mutant = "presented_relaxed_values") {
    Ordering::Relaxed
} else {
    Ordering::Release
};

struct Slot {
    /// `2t + 1` while push `t` writes the slot, `2t + 2` once it has; 0
    /// before the first push.
    seq: AtomicU64,
    drawable_id: AtomicU64,
    presented_bits: AtomicU64,
}

/// A fixed ring of presented readings: any thread pushes, one reader drains
/// (see the module docs).
pub struct PresentedRing {
    /// The next push's ticket.
    head: AtomicU64,
    slots: Box<[Slot]>,
}

impl std::fmt::Debug for PresentedRing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PresentedRing")
            .field("capacity", &self.slots.len())
            .field("pushed", &self.head.load(Ordering::Relaxed))
            .finish()
    }
}

/// The reader's side of a [`PresentedRing`]: its position and what it
/// lost to overflow. One reader per ring.
#[derive(Debug, Default)]
pub struct PresentedReader {
    next: u64,
    dropped: u64,
}

impl PresentedReader {
    /// A reader at the ring's first entry.
    pub const fn new() -> Self {
        Self {
            next: 0,
            dropped: 0,
        }
    }

    /// Entries pushed and overwritten, or given up by a lapped push,
    /// before this reader reached them.
    pub const fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Skip to ticket `to`, counting the tickets passed as dropped.
    const fn skip_to(&mut self, to: u64) {
        if to > self.next {
            self.dropped += to - self.next;
            self.next = to;
        }
    }
}

impl PresentedRing {
    /// A ring of `capacity` entries.
    ///
    /// # Panics
    ///
    /// Panics if `capacity` is zero.
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0, "PresentedRing capacity must be non-zero");
        Self {
            head: AtomicU64::new(0),
            slots: (0..capacity)
                .map(|_| Slot {
                    seq: AtomicU64::new(0),
                    drawable_id: AtomicU64::new(0),
                    presented_bits: AtomicU64::new(0),
                })
                .collect(),
        }
    }

    fn slot(&self, ticket: u64) -> &Slot {
        &self.slots[(ticket % self.slots.len() as u64) as usize]
    }

    /// Push one reading. Any thread; no lock, no allocation. It waits only
    /// for another push's store into the same slot, which needs a full
    /// ring of pushes between the two.
    pub fn push(&self, entry: PresentedEntry) {
        let ticket = self.head.fetch_add(1, Ordering::Relaxed);
        let slot = self.slot(ticket);
        let claim = 2 * ticket + 1;
        let mut seq = slot.seq.load(Ordering::Relaxed);
        loop {
            if seq >= claim {
                // A later push owns the slot: this entry was lapped before
                // it was stored, and the reader counts it as dropped.
                return;
            }
            if seq & 1 == 1 {
                // An earlier push is still storing into the slot.
                spin_loop();
                seq = slot.seq.load(Ordering::Relaxed);
                continue;
            }
            match slot
                .seq
                .compare_exchange_weak(seq, claim, Ordering::Acquire, Ordering::Relaxed)
            {
                Ok(_) => break,
                Err(current) => seq = current,
            }
        }
        slot.drawable_id.store(entry.drawable_id, VALUE_STORE);
        slot.presented_bits
            .store(entry.presented_host_s.to_bits(), VALUE_STORE);
        slot.seq.store(claim + 1, Ordering::Release);
    }

    /// Hand every entry pushed since `reader`'s last drain to `f`, oldest
    /// first. Never waits: it stops at the first entry whose push has not
    /// finished, and the next drain resumes there. Entries overwritten
    /// before the reader reached them are skipped and counted in
    /// [`PresentedReader::dropped`].
    pub fn drain(&self, reader: &mut PresentedReader, mut f: impl FnMut(PresentedEntry)) {
        let capacity = self.slots.len() as u64;
        loop {
            let head = self.head.load(Ordering::Relaxed);
            if head.saturating_sub(reader.next) > capacity {
                reader.skip_to(head - capacity);
            }
            if reader.next >= head {
                return;
            }
            let ticket = reader.next;
            let slot = self.slot(ticket);
            let done = 2 * ticket + 2;
            let seq = slot.seq.load(Ordering::Acquire);
            if seq < done {
                // Push `ticket` has not finished (or not started).
                return;
            }
            if seq > done {
                // A later push, ticket `(seq - 1) / 2`, lapped this one;
                // every ticket a full ring below it is gone too.
                reader.skip_to((seq - 1) / 2 + 1 - capacity);
                continue;
            }
            let drawable_id = slot.drawable_id.load(Ordering::Acquire);
            let presented_bits = slot.presented_bits.load(Ordering::Acquire);
            #[cfg(not(loom_mutant = "presented_skips_seq_recheck"))]
            if slot.seq.load(Ordering::Relaxed) != seq {
                // Lapped while reading: the next round skips it.
                continue;
            }
            reader.next = ticket + 1;
            f(PresentedEntry {
                drawable_id,
                presented_host_s: f64::from_bits(presented_bits),
            });
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::sync::Arc;

    use super::{PresentedEntry, PresentedReader, PresentedRing};

    fn entry(drawable_id: u64) -> PresentedEntry {
        PresentedEntry {
            drawable_id,
            presented_host_s: drawable_id as f64,
        }
    }

    fn drained(ring: &PresentedRing, reader: &mut PresentedReader) -> Vec<u64> {
        let mut ids = Vec::new();
        ring.drain(reader, |entry| ids.push(entry.drawable_id));
        ids
    }

    #[test]
    fn entries_come_out_in_push_order_once() {
        let ring = PresentedRing::new(16);
        let mut reader = PresentedReader::new();
        for id in 1..=5 {
            ring.push(entry(id));
        }
        assert_eq!(drained(&ring, &mut reader), [1, 2, 3, 4, 5]);
        assert!(drained(&ring, &mut reader).is_empty(), "a second drain");
        assert_eq!(reader.dropped(), 0);
    }

    #[test]
    fn a_drain_between_pushes_sees_each_entry_once() {
        let ring = PresentedRing::new(4);
        let mut reader = PresentedReader::new();
        let mut seen = Vec::new();
        for id in 1..=10 {
            ring.push(entry(id));
            seen.extend(drained(&ring, &mut reader));
        }
        assert_eq!(seen, (1..=10).collect::<Vec<_>>());
        assert_eq!(reader.dropped(), 0, "a ring drained every push never laps");
    }

    #[test]
    fn overflow_drops_the_oldest_and_counts_it() {
        let ring = PresentedRing::new(16);
        let mut reader = PresentedReader::new();
        for id in 1..=20 {
            ring.push(entry(id));
        }
        assert_eq!(drained(&ring, &mut reader), (5..=20).collect::<Vec<_>>());
        assert_eq!(reader.dropped(), 4);
    }

    #[test]
    fn a_zero_presented_time_is_kept_as_no_reading() {
        let ring = PresentedRing::new(4);
        let mut reader = PresentedReader::new();
        ring.push(PresentedEntry {
            drawable_id: 7,
            presented_host_s: 0.0,
        });
        let mut entries = Vec::new();
        ring.drain(&mut reader, |entry| entries.push(entry));
        assert_eq!(
            entries.len(),
            1,
            "the entry is kept, so its frame is cleared"
        );
        assert_eq!(entries[0].drawable_id, 7);
        assert_eq!(entries[0].reading_host_s(), None, "0 is not a time");
        assert_eq!(entry(9).reading_host_s(), Some(9.0));
        for bad in [-1.0, f64::NAN, f64::INFINITY] {
            let entry = PresentedEntry {
                drawable_id: 1,
                presented_host_s: bad,
            };
            assert_eq!(entry.reading_host_s(), None, "{bad} is not a time");
        }
    }

    /// Two producers race one reader. Every entry read is whole (its time
    /// is its id), entries read plus entries dropped equal entries pushed
    /// once the producers are quiet, and each producer's entries come out
    /// in its own push order.
    #[test]
    fn two_producers_never_tear_an_entry() {
        const PER_PRODUCER: u64 = 100_000;
        let ring = Arc::new(PresentedRing::new(32));
        let producers: Vec<_> = (0..2_u64)
            .map(|producer| {
                let ring = Arc::clone(&ring);
                std::thread::spawn(move || {
                    for n in 0..PER_PRODUCER {
                        // Producer 0 pushes even ids, producer 1 odd ones.
                        ring.push(entry(n * 2 + producer + 1));
                    }
                })
            })
            .collect();
        let mut reader = PresentedReader::new();
        let mut read = 0_u64;
        let mut last = [0_u64; 2];
        let mut check = |entry: PresentedEntry| {
            assert_eq!(
                entry.presented_host_s, entry.drawable_id as f64,
                "a torn entry"
            );
            let producer = ((entry.drawable_id - 1) % 2) as usize;
            assert!(entry.drawable_id > last[producer], "out of push order");
            last[producer] = entry.drawable_id;
            read += 1;
        };
        while producers.iter().any(|producer| !producer.is_finished()) {
            ring.drain(&mut reader, &mut check);
        }
        for producer in producers {
            producer.join().expect("producer");
        }
        ring.drain(&mut reader, &mut check);
        assert_eq!(read + reader.dropped(), 2 * PER_PRODUCER);
    }
}
