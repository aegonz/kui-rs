//! The frame's pin table: an off-thread cell is pinned on its first read in
//! a frame, so every read of it in that frame sees one value (ADR-048 §3).
//! A replay group's publication is one [`Shared`] cell, so every chart in
//! the group samples one publication; a [`Latest`] read is a per-frame copy
//! (design.md Am-5).
//!
//! The window's UI thread owns one table, sized once. A pin is a refcount
//! bump and, for a `Shared`, one claim; neither allocates. The table is
//! cleared at the frame's end through `&mut`, so no reference a pinned read
//! returned can outlive its claim.

use std::any::Any;
use std::cell::{Cell, OnceCell};
use std::sync::Arc;

use super::latest::{self, Latest, Words};
use super::shared::{self, Shared};

/// The pins of one frame on one UI thread.
pub struct Pins {
    pins: Box<[OnceCell<Pin>]>,
    used: Cell<usize>,
}

enum Pin {
    Shared {
        key: usize,
        cell: Arc<dyn Pinned>,
        slot: usize,
    },
    Latest {
        key: usize,
        /// Keeps the cell, so its address is not reused within the frame.
        _cell: Arc<latest::Inner>,
        words: [u64; 4],
    },
}

/// A `Shared` cell's inner, type-erased for the table.
trait Pinned: Send + Sync {
    fn release(&self, slot: usize);
    fn as_any(&self) -> &dyn Any;
}

impl<T: Send + Sync + 'static> Pinned for shared::Inner<T> {
    fn release(&self, slot: usize) {
        shared::Inner::release(self, slot);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Pins {
    /// A table for up to `capacity` distinct cells per frame.
    pub fn new(capacity: usize) -> Self {
        Self {
            pins: (0..capacity).map(|_| OnceCell::new()).collect(),
            used: Cell::new(0),
        }
    }

    /// Cells pinned this frame.
    pub fn len(&self) -> usize {
        self.used.get()
    }

    /// Whether nothing is pinned.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `cell`'s publication for this frame: claimed on the first read,
    /// the same one on every later read until [`Self::clear`].
    ///
    /// # Panics
    ///
    /// When the table is full.
    pub fn shared<T: Send + Sync + 'static>(&self, cell: &Shared<T>) -> &T {
        let key = Arc::as_ptr(&cell.inner).cast::<()>().addr();
        let pin = self.find(key).unwrap_or_else(|| {
            // Before the claim: a claim taken and then dropped by the full
            // table's panic would never be released.
            self.assert_room();
            let slot = cell.inner.claim();
            self.push(Pin::Shared {
                key,
                cell: Arc::clone(&cell.inner) as Arc<dyn Pinned>,
                slot,
            })
        });
        let Pin::Shared { cell, slot, .. } = pin else {
            unreachable!("a key names one cell")
        };
        let inner = cell
            .as_any()
            .downcast_ref::<shared::Inner<T>>()
            .expect("a key names one cell, of one type");
        // SAFETY: the pin holds the slot's claim until `clear`, which takes
        // `&mut self`, so it outlives every `&T` this `&self` lends.
        unsafe { inner.pinned(*slot) }
    }

    /// `cell`'s value for this frame: copied on the first read, the same
    /// copy on every later read until [`Self::clear`].
    ///
    /// # Panics
    ///
    /// When the table is full.
    pub fn latest<T: Words>(&self, cell: &Latest<T>) -> T {
        let key = Arc::as_ptr(&cell.inner).cast::<()>().addr();
        let pin = self.find(key).unwrap_or_else(|| {
            self.push(Pin::Latest {
                key,
                _cell: Arc::clone(&cell.inner),
                words: cell.inner.read(T::WORDS),
            })
        });
        let Pin::Latest { words, .. } = pin else {
            unreachable!("a key names one cell")
        };
        T::from_words(*words)
    }

    /// End the frame: release every claim.
    pub fn clear(&mut self) {
        let used = std::mem::take(self.used.get_mut());
        for pin in &mut self.pins[..used] {
            if let Some(Pin::Shared { cell, slot, .. }) = pin.take() {
                cell.release(slot);
            }
        }
    }

    fn find(&self, key: usize) -> Option<&Pin> {
        self.pins[..self.used.get()]
            .iter()
            .filter_map(OnceCell::get)
            .find(|pin| match pin {
                Pin::Shared { key: k, .. } | Pin::Latest { key: k, .. } => *k == key,
            })
    }

    fn assert_room(&self) {
        assert!(
            self.used.get() < self.pins.len(),
            "the pin table holds {} cells a frame",
            self.pins.len()
        );
    }

    fn push(&self, pin: Pin) -> &Pin {
        self.assert_room();
        let used = self.used.get();
        self.used.set(used + 1);
        self.pins[used].get_or_init(|| pin)
    }
}

impl Drop for Pins {
    fn drop(&mut self) {
        self.clear();
    }
}

impl std::fmt::Debug for Pins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pins")
            .field("used", &self.len())
            .field("capacity", &self.pins.len())
            .finish()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::super::{Changes, SharedTx};
    use super::*;

    #[test]
    fn every_read_in_a_frame_sees_the_first_one() {
        let changes = Changes::new(8, || {});
        let (replay, mut publish) = Shared::new(&changes, vec![1_u32]);
        let (price, mut tick) = Latest::new(&changes, 10.0_f64);
        let second_reader = replay.clone();
        let mut pins = Pins::new(4);
        let chart_a = pins.shared(&replay);
        assert_eq!(pins.latest(&price), 10.0);
        publish.store(vec![2]);
        tick.store(11.0);
        let chart_b = pins.shared(&second_reader);
        assert_eq!((chart_a, chart_b), (&vec![1], &vec![1]), "one publication");
        assert_eq!(pins.latest(&price), 10.0, "one copy");
        assert_eq!(*replay.get(), [2], "an unpinned read sees the new one");
        assert_eq!(pins.len(), 2);
        pins.clear();
        assert!(pins.is_empty());
        assert_eq!(pins.shared(&replay), &[2]);
        assert_eq!(pins.latest(&price), 11.0);
    }

    #[test]
    fn a_pin_holds_its_slot_until_the_frame_ends() {
        let changes = Changes::new(8, || {});
        let (cell, mut tx) = Shared::new(&changes, 0_u64);
        let mut pins = Pins::new(1);
        assert_eq!(*pins.shared(&cell), 0);
        // Many stores while pinned: the pinned slot is never recycled.
        for k in 1..100 {
            tx.store(k);
        }
        assert_eq!(*pins.shared(&cell), 0);
        pins.clear();
        assert_eq!(*pins.shared(&cell), 99);
    }

    /// Whether the cell's first value, in slot 0, is handed back within a
    /// few stores: it is unless a claim on slot 0 is still counted.
    fn first_slot_comes_back(tx: &mut SharedTx<u64>) -> bool {
        let mut handed_back = Vec::new();
        for k in 1..=8 {
            tx.store_with(|old| {
                handed_back.extend(old);
                k
            });
        }
        handed_back.contains(&0)
    }

    #[test]
    fn dropping_the_table_releases_its_claims() {
        let changes = Changes::new(8, || {});
        let (cell, mut tx) = Shared::new(&changes, 0_u64);
        let pins = Pins::new(1);
        assert_eq!(*pins.shared(&cell), 0);
        drop(pins);
        assert!(first_slot_comes_back(&mut tx));
    }

    #[test]
    fn a_full_table_takes_no_claim() {
        let changes = Changes::new(8, || {});
        let (price, _) = Latest::new(&changes, 1_u8);
        let (cell, mut tx) = Shared::new(&changes, 0_u64);
        let mut pins = Pins::new(1);
        pins.latest(&price);
        let refused =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| *pins.shared(&cell)));
        assert!(refused.is_err(), "the table is full");
        pins.clear();
        assert!(first_slot_comes_back(&mut tx), "no claim was left behind");
    }

    #[test]
    #[should_panic(expected = "holds 1 cells a frame")]
    fn a_full_table_refuses_another_cell() {
        let changes = Changes::new(8, || {});
        let (a, _) = Latest::new(&changes, 1_u8);
        let (b, _) = Latest::new(&changes, 2_u8);
        let pins = Pins::new(1);
        pins.latest(&a);
        pins.latest(&b);
    }
}
